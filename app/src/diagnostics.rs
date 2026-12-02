use crate::{log_time::local_timestamp, workspace::Workspace};
use anyhow::{Context as _, Result, ensure};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, WindowExt,
    button::Button,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
};
use std::{fmt::Write as _, io::Write as _, path::Path, time::SystemTime};
use wirehub_core::{
    DeviceIoDiagnostics, FrameDirection, IoEvent, IoOrigin, IoOutcome, IoTotals, WireFrame,
};

struct DeviceReport {
    target: String,
    details: String,
    problem: bool,
}

struct Diagnostics {
    owner: WeakEntity<Workspace>,
    search: Entity<InputState>,
    problems_only: bool,
    reports: Vec<DeviceReport>,
    focused_device_id: String,
    focused_device_name: String,
    focused_io: Option<DeviceIoDiagnostics>,
    show_frames: bool,
    exporting: bool,
    notice: Option<String>,
}

impl Diagnostics {
    fn reports(workspace: &Workspace) -> Vec<DeviceReport> {
        let mut reports = Vec::new();
        for channel in &workspace.project.channels {
            for device in &channel.devices {
                let snapshot = workspace
                    .acquisition
                    .as_ref()
                    .and_then(|engine| engine.snapshot(&device.id));
                let (details, problem) = match snapshot {
                    None => ("采集已停止".to_owned(), true),
                    Some(snapshot) => {
                        let bad_tags = snapshot
                            .samples
                            .values()
                            .filter(|sample| sample.quality == wirehub_core::Quality::Bad)
                            .count();
                        let status = if snapshot.connected {
                            "在线".to_owned()
                        } else if let Some(retry_delay) = snapshot.retry_delay {
                            format!(
                                "等待重连 · 连续失败 {} 次 · 间隔 {} ms",
                                snapshot.consecutive_failures,
                                retry_delay.as_millis()
                            )
                        } else {
                            "等待连接".to_owned()
                        };
                        let last_good = snapshot
                            .last_good
                            .map_or_else(|| "无".to_owned(), local_timestamp);
                        let io = &snapshot.io;
                        let read_failure = io.reads.failed.saturating_add(io.reads.invalid_replies);
                        let reads = format!(
                            "读批次 · 完成 {} · 超时 {} · 失败 {read_failure} · {}",
                            io.reads.completed,
                            io.reads.timeouts,
                            timing(&io.reads)
                        );
                        let points = format!(
                            "读点数 · 正常 {} · 不确定 {} · 异常 {} · 订阅通知 {}",
                            io.read_good_points,
                            io.read_uncertain_points,
                            io.read_bad_points,
                            io.notification_points
                        );
                        let writes = format!(
                            "写入 · 确认 {} · 拒绝 {} · 超时 {} · 通信异常 {} · {}",
                            io.writes.completed,
                            io.writes.rejected,
                            io.writes.timeouts,
                            io.writes.failed,
                            timing(&io.writes)
                        );
                        (
                            format!(
                                "{status} · 会话失败 {} 次 · 异常点 {bad_tags} · 最近有效读数 {last_good}\n{}\n{reads}\n{points}\n{writes}",
                                snapshot.failures, snapshot.message
                            ),
                            !snapshot.connected || bad_tags != 0,
                        )
                    }
                };
                reports.push(DeviceReport {
                    target: format!("{} / {} · {}", channel.name, device.name, device.address),
                    details,
                    problem,
                });
            }
        }
        reports
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(workspace) = self.owner.upgrade() {
            let workspace = workspace.read(cx);
            self.reports = Self::reports(workspace);
            self.focused_io = workspace
                .acquisition
                .as_ref()
                .and_then(|engine| engine.io_diagnostics(&self.focused_device_id));
        }
        cx.notify();
    }

    fn change_capture(&mut self, enabled: Option<bool>, cx: &mut Context<Self>) {
        let outcome = self.owner.upgrade().and_then(|workspace| {
            let engine = workspace.read(cx).acquisition.as_ref()?;
            Some(match enabled {
                Some(enabled) if self.show_frames => {
                    engine.set_frame_capture(&self.focused_device_id, enabled)
                }
                Some(enabled) => engine.set_io_capture(&self.focused_device_id, enabled),
                None => engine.reset_io_diagnostics(&self.focused_device_id),
            })
        });
        self.notice = match outcome {
            Some(Ok(())) => None,
            Some(Err(error)) => Some(format!("{error:#}")),
            None => Some("请先启动采集".to_owned()),
        };
        self.reload(cx);
    }

    fn records(&self) -> Vec<String> {
        let Some(io) = &self.focused_io else {
            return Vec::new();
        };
        if self.show_frames {
            io.frames().iter().rev().map(format_frame).collect()
        } else {
            io.events().iter().rev().map(format_event).collect()
        }
    }

    fn copy_records(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        let records = self.records();
        if records.is_empty() {
            return;
        }
        let text = records.join("\r\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.notice = Some("已复制当前记录".to_owned());
    }

    fn record_title(&self) -> String {
        let record_type = if self.show_frames {
            "TX/RX 报文"
        } else {
            "驱动操作"
        };
        format!("{record_type}记录 · {}", self.focused_device_name)
    }

    fn export_report(&mut self, cx: &mut Context<Self>) {
        if self.exporting {
            return;
        }
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let workspace = owner.read(cx);
        let directory = workspace
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let search = self.search.read(cx).value();
        let records = self.records();
        let title = self.record_title();
        let text = format_report(
            &workspace.project.name,
            SystemTime::now(),
            visible_reports(&self.reports, &search, self.problems_only),
            self.focused_io.as_ref().map(|_| RecordSection {
                title: &title,
                lines: &records,
            }),
        );

        // Keep the report from the moment the user clicked, even if the view refreshes later.
        self.exporting = true;
        self.notice = None;
        cx.notify();
        let picker = cx.prompt_for_new_path(&directory, Some("WireHub-通信诊断.txt"));
        cx.spawn(async move |entity, cx| {
            let outcome: Result<_> = async {
                let Some(path) = picker.await?? else {
                    return Ok(None);
                };
                cx.background_executor()
                    .spawn(async move {
                        save_report(&path, &text)
                            .with_context(|| format!("无法保存 {}", path.display()))?;
                        Ok(Some(path))
                    })
                    .await
            }
            .await;
            let _ = entity.update(cx, |view, cx| {
                view.exporting = false;
                view.notice = match outcome {
                    Ok(Some(path)) => Some(format!("已导出诊断 · {}", path.display())),
                    Ok(None) => None,
                    Err(error) => Some(format!("导出失败 · {error:#}")),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

fn visible_reports<'a>(
    reports: &'a [DeviceReport],
    search: &str,
    problems_only: bool,
) -> impl Iterator<Item = &'a DeviceReport> {
    let filter = search.trim().to_lowercase();
    reports.iter().filter(move |report| {
        (!problems_only || report.problem)
            && (filter.is_empty()
                || report.target.to_lowercase().contains(&filter)
                || report.details.to_lowercase().contains(&filter))
    })
}

struct RecordSection<'a> {
    title: &'a str,
    lines: &'a [String],
}

fn format_report<'a>(
    project: &str,
    exported_at: SystemTime,
    reports: impl Iterator<Item = &'a DeviceReport>,
    records: Option<RecordSection<'_>>,
) -> String {
    let mut lines = vec![
        "WireHub 通信诊断".to_owned(),
        format!("项目：{project}"),
        format!("导出时间：{}", local_timestamp(exported_at)),
        String::new(),
        "设备状态与统计".to_owned(),
    ];
    let mut reports = reports.peekable();
    if reports.peek().is_none() {
        lines.push("没有符合条件的设备".to_owned());
        lines.push(String::new());
    }
    for report in reports {
        lines.push(report.target.clone());
        lines.extend(report.details.lines().map(str::to_owned));
        lines.push(String::new());
    }
    if let Some(records) = records {
        lines.push(records.title.to_owned());
        if records.lines.is_empty() {
            lines.push("暂无记录".to_owned());
        } else {
            lines.extend_from_slice(records.lines);
        }
    }
    lines.push(String::new());
    lines.join("\r\n")
}

/// Flush the report before replacing the selected text file on the same volume.
fn save_report(path: &Path, text: &str) -> Result<()> {
    ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("txt")),
        "诊断报告文件名应以 .txt 结尾"
    );
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(text.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

fn timing(totals: &IoTotals) -> String {
    match (totals.last, totals.mean_ms()) {
        (Some(last), Some(mean)) => format!(
            "耗时 {:.2} / {mean:.2} / {:.2} ms（末次 / 平均 / 最大）",
            last.as_secs_f64() * 1000.,
            totals.max.as_secs_f64() * 1000.,
        ),
        _ => "耗时 —".to_owned(),
    }
}

fn format_event(event: &IoEvent) -> String {
    let operation = match event.origin {
        IoOrigin::Periodic => "周期读取",
        IoOrigin::Manual => "手动刷新",
        IoOrigin::SingleWrite => "单点写入",
        IoOrigin::BatchWrite => "批量写入",
    };
    let outcome = match event.outcome {
        IoOutcome::Completed => "完成",
        IoOutcome::Rejected => "设备拒绝",
        IoOutcome::TimedOut => "超时",
        IoOutcome::InvalidReply => "响应点数不符",
        IoOutcome::Failed => "通信异常",
    };
    format!(
        "{} · {operation} · {outcome} · {} 点 · {:.2} ms",
        local_timestamp(event.finished_at),
        event.requested_points,
        event.elapsed.as_secs_f64() * 1000.,
    )
}

fn format_frame(frame: &WireFrame) -> String {
    let direction = match frame.direction {
        FrameDirection::Tx => "TX",
        FrameDirection::Rx => "RX",
    };
    let mut line = format!(
        "{} · {direction} · {} 字节 ·",
        local_timestamp(frame.recorded_at),
        frame.frame_bytes,
    );
    for byte in frame.preview() {
        let _ = write!(line, " {byte:02X}");
    }
    if frame.frame_bytes > frame.preview().len() {
        line.push_str(" …");
    }
    line
}

impl Render for Diagnostics {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let search = self.search.read(cx).value();
        let visible: Vec<_> = visible_reports(&self.reports, &search, self.problems_only).collect();
        let theme = cx.theme();
        let frame_support = self
            .focused_io
            .as_ref()
            .is_some_and(DeviceIoDiagnostics::supports_frames);
        let capturing = self.focused_io.as_ref().is_some_and(|io| {
            if self.show_frames {
                io.is_capturing_frames()
            } else {
                io.is_capturing()
            }
        });
        let records = self.records();
        let capture_title = self.record_title();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().child(Input::new(&self.search)))
                    .child(
                        Button::new("refresh-diagnostics")
                            .label("刷新")
                            .on_click(cx.listener(|view, _, _, cx| view.reload(cx))),
                    )
                    .child(
                        Button::new("export-diagnostics")
                            .label("导出报告…")
                            .disabled(self.exporting)
                            .on_click(cx.listener(|view, _, _, cx| view.export_report(cx))),
                    ),
            )
            .child(
                Checkbox::new("diagnostics-problems")
                    .label("仅显示异常设备")
                    .checked(self.problems_only)
                    .on_click(cx.listener(|view, checked, _, cx| {
                        view.problems_only = *checked;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("diagnostic-devices")
                    .max_h(px(190.))
                    .overflow_y_scroll()
                    .when(visible.is_empty(), |view| view.child("没有符合条件的设备"))
                    .children(visible.into_iter().map(|report| {
                        div()
                            .border_t_1()
                            .border_color(theme.border)
                            .py(px(6.))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(report.target.clone()),
                            )
                            .children(report.details.lines().map(|line| {
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child(line.to_owned())
                            }))
                    })),
            )
            .when(self.focused_io.is_some(), |view| {
                view.child(div().font_weight(FontWeight::SEMIBOLD).child(capture_title))
                    .when(frame_support, |view| {
                        view.child(
                            Checkbox::new("view-wire-frames")
                                .label("查看 TX/RX 报文")
                                .checked(self.show_frames)
                                .on_click(cx.listener(|view, checked, _, cx| {
                                    view.show_frames = *checked;
                                    view.notice = None;
                                    view.reload(cx);
                                })),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                Checkbox::new("capture-diagnostics")
                                    .label(if self.show_frames {
                                        "记录当前设备报文"
                                    } else {
                                        "记录当前设备操作"
                                    })
                                    .checked(capturing)
                                    .on_click(cx.listener(|view, enabled, _, cx| {
                                        view.change_capture(Some(*enabled), cx);
                                    })),
                            )
                            .child(
                                Button::new("copy-driver-operations")
                                    .label("复制记录")
                                    .disabled(records.is_empty())
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.copy_records(cx);
                                    })),
                            )
                            .child(
                                Button::new("reset-driver-operations")
                                    .label("清零当前设备统计和记录")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.change_capture(None, cx);
                                    })),
                            ),
                    )
                    .when(self.show_frames, |view| {
                        view.child(
                            div()
                                .text_color(theme.muted_foreground)
                                .child("显示每帧前 48 字节，预览可能包含设备数据。"),
                        )
                    })
                    .child(
                        div()
                            .id("diagnostic-operations")
                            .max_h(px(120.))
                            .overflow_y_scroll()
                            .text_color(theme.muted_foreground)
                            .when(records.is_empty(), |view| view.child("暂无记录"))
                            .children(records.into_iter().map(|line| div().child(line))),
                    )
            })
            .children(
                self.notice
                    .as_ref()
                    .map(|notice| div().child(notice.clone())),
            )
    }
}

impl Workspace {
    pub(crate) fn show_diagnostics(&self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let reports = Diagnostics::reports(self);
        let focused_device_id = self.selected_device.clone();
        let focused_device_name = self
            .device()
            .map_or_else(String::new, |device| device.name.clone());
        let focused_io = self
            .acquisition
            .as_ref()
            .and_then(|engine| engine.io_diagnostics(&focused_device_id));
        let diagnostics = cx.new(|cx| {
            let search =
                cx.new(|cx| InputState::new(window, cx).placeholder("按设备、地址或错误筛选"));
            cx.subscribe(&search, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
            Diagnostics {
                owner,
                search,
                reports,
                problems_only: false,
                focused_device_id,
                focused_device_name,
                focused_io,
                show_frames: false,
                exporting: false,
                notice: None,
            }
        });
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("通信诊断")
                .width(px(740.))
                .alert()
                .child(diagnostics.clone())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{DeviceReport, RecordSection, format_report, save_report, visible_reports};
    use anyhow::Result;
    use std::time::UNIX_EPOCH;

    #[test]
    fn export_keeps_the_visible_devices_and_selected_record_kind() {
        let reports = [
            DeviceReport {
                target: "一线 / PLC-A".to_owned(),
                details: "在线\n读批次 · 完成 4".to_owned(),
                problem: false,
            },
            DeviceReport {
                target: "二线 / PLC-B".to_owned(),
                details: "等待重连\n读批次 · 超时 2".to_owned(),
                problem: true,
            },
        ];
        assert_eq!(visible_reports(&reports, "", true).count(), 1);
        assert_eq!(visible_reports(&reports, "超时", false).count(), 1);
        let records = ["TX · 3 字节 · 01 02 03".to_owned()];
        let visible = visible_reports(&reports, "pLc-b", true);
        let text = format_report(
            "产线监控",
            UNIX_EPOCH,
            visible,
            Some(RecordSection {
                title: "TX/RX 报文记录 · PLC-A",
                lines: &records,
            }),
        );
        assert!(text.contains("项目：产线监控"));
        assert!(text.contains("二线 / PLC-B\r\n等待重连\r\n读批次 · 超时 2"));
        assert!(!text.contains("一线 / PLC-A"));
        assert!(text.contains("TX/RX 报文记录 · PLC-A\r\nTX · 3 字节 · 01 02 03"));
        assert!(!text.contains("驱动操作"));

        let empty = format_report(
            "产线监控",
            UNIX_EPOCH,
            visible_reports(&reports, "不存在", false),
            None,
        );
        assert!(empty.contains("没有符合条件的设备"));
        assert!(!empty.contains("记录 ·"));
    }

    #[test]
    fn save_replaces_the_text_report_and_preserves_other_files() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let report = directory.path().join("诊断.TXT");
        let project = directory.path().join("项目.wirehub.json");
        std::fs::write(&project, "项目内容")?;
        std::fs::write(&report, "旧记录")?;

        save_report(&report, "设备诊断\r\n")?;
        assert_eq!(std::fs::read_to_string(&report)?, "设备诊断\r\n");
        assert!(save_report(&project, "设备诊断").is_err());
        assert_eq!(std::fs::read_to_string(&project)?, "项目内容");
        Ok(())
    }
}
