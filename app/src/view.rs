use crate::{
    context_actions::ContextActions,
    log_time::local_clock,
    tag_table::clock,
    workspace::{Command, Workspace},
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, Icon, IconName, Root, Sizable, Theme,
    button::{Button, ButtonVariants},
    input::Input,
    list::ListItem,
    menu::ContextMenuExt,
    table::Table,
    tree::tree,
};
use wirehub_core::{Access, ScalingMethod};

fn row() -> Div {
    div().flex().items_center()
}
fn column() -> Div {
    div().flex().flex_col()
}

fn panel_header(title: &'static str, theme: &Theme) -> Div {
    row()
        .h(px(30.))
        .flex_shrink_0()
        .px(px(10.))
        .border_b_1()
        .border_color(theme.border)
        .bg(theme.muted)
        .font_weight(FontWeight::SEMIBOLD)
        .child(title)
}

fn divider(theme: &Theme) -> Div {
    div().w(px(1.)).h(px(22.)).flex_shrink_0().bg(theme.border)
}

impl Workspace {
    fn button(&self, label: &'static str, command: Command, cx: &Context<Self>) -> Button {
        Button::new(label)
            .label(label)
            .compact()
            .outline()
            .disabled(
                self.busy
                    || (self.write_pending && matches!(command, Command::New | Command::Open)),
            )
            .on_click(cx.listener(move |view, _, window, cx| view.command(command, window, cx)))
    }

    fn menus(&self, theme: &Theme) -> Div {
        div()
            .h(px(25.))
            .w_full()
            .flex_shrink_0()
            .px(px(6.))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(self.menu_bar.clone())
    }

    fn opcua_shortcuts(&self, cx: &Context<Self>) -> Div {
        let running = self.ua.has_endpoint();
        let (label, icon) = if running {
            ("停止 OPC UA", IconName::Close)
        } else {
            ("启动 OPC UA", IconName::ChevronRight)
        };
        row()
            .flex_shrink_0()
            .gap(px(5.))
            .child(self.button(label, Command::ToggleUa, cx).icon(icon))
            .child(
                self.button("端点设置", Command::ConfigureUa, cx)
                    .icon(IconName::Settings)
                    .disabled(self.busy || running),
            )
    }

    fn toolbar(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let running = self.acquisition.is_some();
        let toggle = if running {
            "停止采集"
        } else {
            "启动采集"
        };
        let status = if running { "采集中" } else { "已停止" };
        let name = self
            .path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|file| file.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.project.name.clone());
        let name = if self.dirty {
            format!("{name} *")
        } else {
            name
        };
        row()
            .h(px(43.))
            .flex_shrink_0()
            .px(px(9.))
            .gap(px(5.))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .child(self.button("新建", Command::New, cx).icon(IconName::File))
            .child(
                self.button("打开", Command::Open, cx)
                    .icon(IconName::FolderOpen),
            )
            .child(self.button("保存", Command::Save, cx).icon(IconName::Check))
            .child(
                self.button("另存为", Command::SaveAs, cx)
                    .icon(IconName::Copy),
            )
            .child(divider(theme).mx(px(4.)))
            .child(
                self.button(toggle, Command::Toggle, cx)
                    .primary()
                    .icon(if running {
                        IconName::Close
                    } else {
                        IconName::ChevronRight
                    }),
            )
            .child(
                div()
                    .px(px(7.))
                    .flex_shrink_0()
                    .text_color(theme.muted_foreground)
                    .child(status),
            )
            .child(divider(theme).mx(px(4.)))
            .child(self.opcua_shortcuts(cx))
            .child(div().flex_1())
            .child(
                div()
                    .min_w_0()
                    .max_w(px(290.))
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(name),
            )
            .child(divider(theme).mx(px(4.)))
            .child(
                self.button(if self.dark { "浅色" } else { "深色" }, Command::Theme, cx)
                    .icon(if self.dark {
                        IconName::Sun
                    } else {
                        IconName::Moon
                    }),
            )
    }

    fn explorer(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let owner = cx.weak_entity();
        let tree_owner = owner.clone();
        let device_tree = tree(&self.devices, move |index, entry, _, _, _| {
            let icon = if entry.is_folder() {
                if entry.is_expanded() {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                }
            } else {
                IconName::Frame
            };
            let is_device = entry.depth() == 1;
            let actions = if is_device {
                ContextActions::device(tree_owner.clone(), &entry.item().id, Some(index))
            } else {
                ContextActions::workspace(tree_owner.clone())
            };
            ListItem::new(index)
                .w_full()
                .h(px(27.))
                .px_0()
                .py_0()
                .child(
                    row()
                        .w_full()
                        .h(px(27.))
                        .pl(px(8. + 17. * entry.depth() as f32))
                        .pr(px(8.))
                        .gap(px(7.))
                        .min_w_0()
                        .child(Icon::new(icon).with_size(px(14.)))
                        .child(div().truncate().child(entry.item().label.clone()))
                        .context_menu(move |menu, window, cx| {
                            if is_device {
                                actions.device_menu(menu, cx)
                            } else {
                                actions.explorer_menu(menu, window, cx)
                            }
                        }),
                )
        });
        let header_actions = ContextActions::workspace(owner.clone());
        let empty_actions = ContextActions::workspace(owner);
        let tree_body = div()
            .flex_1()
            .min_h_0()
            .p(px(3.))
            .when(self.project.channels.is_empty(), |body| {
                body.child(
                    div().id("explorer-empty").size_full().child(
                        div()
                            .size_full()
                            .p(px(8.))
                            .text_color(theme.muted_foreground)
                            .child("项目中没有设备")
                            .context_menu(move |menu, window, cx| {
                                empty_actions.explorer_menu(menu, window, cx)
                            }),
                    ),
                )
            })
            .when(!self.project.channels.is_empty(), |body| {
                body.child(device_tree.size_full())
            });

        column()
            .w(px(202.))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(theme.border)
            .child(div().id("explorer-header").flex_shrink_0().child(
                panel_header("项目资源管理器", theme).context_menu(move |menu, window, cx| {
                    header_actions.explorer_menu(menu, window, cx)
                }),
            ))
            .child(tree_body)
            .child(
                div()
                    .p(px(6.))
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .child(
                        self.button("添加模拟设备", Command::Add, cx)
                            .icon(IconName::Plus)
                            .w_full(),
                    ),
            )
    }

    fn monitor(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let Some(device) = self.device() else {
            return column()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("项目中没有设备"),
                )
                .child(
                    self.button("添加模拟设备", Command::Add, cx)
                        .icon(IconName::Plus),
                );
        };

        let channel = self.project.channels.iter().find(|channel| {
            channel
                .devices
                .iter()
                .any(|candidate| candidate.id == self.selected_device)
        });
        let breadcrumb = format!(
            "{}  /  {}",
            channel.map_or("", |channel| channel.name.as_str()),
            device.name
        );
        let (status, status_color) = self.device_status(theme);
        let scan_mode = if device.scan_mode.is_periodic() {
            format!("扫描周期 {} ms", device.scan_ms)
        } else {
            "仅按需采集".to_owned()
        };
        let summary = column()
            .min_w_0()
            .gap(px(3.))
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(breadcrumb),
            )
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(format!("{}   ·   {scan_mode}", device.address)),
            );
        let tag_actions = ContextActions::device(cx.weak_entity(), &device.id, None);
        column()
            .size_full()
            .min_w_0()
            .child(
                row()
                    .h(px(53.))
                    .flex_shrink_0()
                    .px(px(11.))
                    .gap(px(10.))
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(summary)
                    .child(
                        row()
                            .flex_shrink_0()
                            .gap(px(6.))
                            .child(div().size(px(7.)).rounded_full().bg(status_color))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(status_color)
                                    .child(status),
                            ),
                    ),
            )
            .child(
                row()
                    .h(px(29.))
                    .flex_shrink_0()
                    .px(px(10.))
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div().id("tag-section-header").h_full().child(
                            row()
                                .h_full()
                                .pr(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("实时 Tag")
                                .context_menu(move |menu, _, cx| {
                                    tag_actions.tag_section_menu(menu, cx)
                                }),
                        ),
                    )
                    .child(
                        row()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{} 个 Tag", device.tags().count())),
                            )
                            .child(
                                div()
                                    .w(px(172.))
                                    .child(Input::new(&self.tag_filter).small()),
                            ),
                    ),
            )
            .child(
                div().flex_1().min_h_0().min_w_0().child(
                    Table::new(&self.tag_table)
                        .small()
                        .stripe(true)
                        .bordered(false),
                ),
            )
            .when(self.tag().is_some(), |workspace| {
                workspace.child(self.trend_pane(theme))
            })
    }

    fn device_status(&self, theme: &Theme) -> (&'static str, Hsla) {
        if self.acquisition.is_none() {
            ("已停止", theme.muted_foreground)
        } else if self.snapshot.connected {
            ("在线", theme.success)
        } else if self.snapshot.failures > 0 {
            ("重连等待", theme.warning)
        } else {
            ("等待连接", theme.muted_foreground)
        }
    }

    fn trend_pane(&self, theme: &Theme) -> Div {
        let Some(tag) = self.tag() else {
            return div();
        };
        let current = self
            .snapshot
            .samples
            .get(&tag.id)
            .and_then(|sample| sample.value.as_ref())
            .map(ToString::to_string)
            .unwrap_or_else(|| "—".into());
        let points: Vec<_> = self.trend.iter().copied().collect();
        let accent = theme.primary;
        let grid_line = theme.table_row_border;
        let chart = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let start_x = bounds.origin.x;
                let start_y = bounds.origin.y;
                for index in 0..4 {
                    let y = start_y + bounds.size.height * (index as f32 / 3.);
                    let mut grid = PathBuilder::stroke(px(1.));
                    grid.move_to(point(start_x, y));
                    grid.line_to(point(start_x + bounds.size.width, y));
                    if let Ok(path) = grid.build() {
                        window.paint_path(path, grid_line);
                    }
                }

                let [first, .., last] = points.as_slice() else {
                    return;
                };
                let range_start = points
                    .iter()
                    .map(|(_, value)| *value)
                    .fold(f64::INFINITY, f64::min);
                let range_end = points
                    .iter()
                    .map(|(_, value)| *value)
                    .fold(f64::NEG_INFINITY, f64::max);
                let elapsed = last
                    .0
                    .duration_since(first.0)
                    .unwrap_or_default()
                    .as_secs_f64()
                    .max(0.001);

                let mut line = PathBuilder::stroke(px(1.7));
                for (index, (time, value)) in points.iter().enumerate() {
                    let offset = time
                        .duration_since(first.0)
                        .unwrap_or_default()
                        .as_secs_f64();
                    let vertical = if range_end > range_start {
                        0.86 - 0.72 * (value - range_start) / (range_end - range_start)
                    } else {
                        0.5
                    };
                    let position = point(
                        start_x + bounds.size.width * (offset / elapsed) as f32,
                        start_y + bounds.size.height * vertical as f32,
                    );
                    if index == 0 {
                        line.move_to(position);
                    } else {
                        line.line_to(position);
                    }
                }
                if let Ok(path) = line.build() {
                    window.paint_path(path, accent);
                }
            },
        )
        .h(px(53.))
        .w_full();
        let note = if self.trend.len() >= 2 {
            format!("最近 {} 个样本", self.trend.len())
        } else {
            "等待可绘制的数据".into()
        };
        column()
            .h(px(118.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme.border)
            .child(panel_header("选中点趋势", theme))
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .px(px(10.))
                    .gap(px(17.))
                    .child(
                        column()
                            .w(px(152.))
                            .flex_shrink_0()
                            .gap(px(2.))
                            .child(div().truncate().child(tag.name.clone()))
                            .child(
                                row()
                                    .gap(px(5.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(22.))
                                            .font_family(theme.mono_font_family.clone())
                                            .truncate()
                                            .child(current),
                                    )
                                    .child(
                                        div()
                                            .text_color(theme.muted_foreground)
                                            .child(tag.unit.clone()),
                                    ),
                            ),
                    )
                    .child(
                        column().flex_1().min_w_0().gap(px(2.)).child(chart).child(
                            div()
                                .text_size(px(11.))
                                .text_color(theme.muted_foreground)
                                .child(note),
                        ),
                    ),
            )
    }

    fn inspector(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let mut panel = column()
            .w(px(226.))
            .h_full()
            .flex_shrink_0()
            .border_l_1()
            .border_color(theme.border)
            .child(panel_header("Tag 属性", theme));
        let (Some(device), Some(tag)) = (self.device(), self.tag()) else {
            return panel.child(
                div()
                    .p(px(9.))
                    .text_color(theme.muted_foreground)
                    .child("请选择 Tag"),
            );
        };

        let group = device
            .groups
            .iter()
            .find(|group| group.tags.iter().any(|item| item.id == tag.id));
        let sample = self.snapshot.samples.get(&tag.id);
        let access = if tag.access == Access::ReadWrite {
            "读写"
        } else {
            "只读"
        };
        let mut properties = vec![
            ("名称", tag.name.clone()),
            ("标识", tag.id.clone()),
            (
                "点组",
                group.map(|group| group.name.clone()).unwrap_or_default(),
            ),
            ("地址", tag.address.clone()),
            (
                if tag.scaling.is_some() {
                    "设备类型"
                } else {
                    "类型"
                },
                format!("{:?}", tag.data_type),
            ),
            ("权限", access.into()),
            (
                "扫描周期",
                format!("{} ms", tag.scan_ms.unwrap_or(device.scan_ms)),
            ),
            ("单位", tag.unit.clone()),
            ("描述", tag.description.clone()),
            (
                "源时间 UTC",
                sample
                    .and_then(|sample| sample.source_timestamp)
                    .map(clock)
                    .unwrap_or_default(),
            ),
            (
                "接收时间 UTC",
                sample
                    .map(|sample| clock(sample.server_timestamp))
                    .unwrap_or_default(),
            ),
        ];
        if let Some(scaling) = tag.scaling {
            properties.extend([
                (
                    "换算方式",
                    match scaling.method {
                        ScalingMethod::Linear => "线性",
                        ScalingMethod::SquareRoot => "平方根",
                    }
                    .into(),
                ),
                ("发布类型", format!("{:?}", tag.published_data_type())),
                (
                    "原始量程",
                    format!("{} 至 {}", scaling.raw_low, scaling.raw_high),
                ),
                (
                    "工程量程",
                    format!(
                        "{} 至 {}",
                        scaling.engineering_low, scaling.engineering_high
                    ),
                ),
                (
                    "设备原始值",
                    sample
                        .and_then(|sample| sample.raw_value.as_ref())
                        .map(ToString::to_string)
                        .unwrap_or_default(),
                ),
            ]);
        }
        let mut content = column()
            .id("property-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        for (key, value) in properties {
            content = content.child(
                div()
                    .flex()
                    .min_h(px(27.))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.table_row_border)
                    .child(
                        div()
                            .w(px(90.))
                            .flex_shrink_0()
                            .p(px(6.))
                            .bg(theme.muted)
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child(key),
                    )
                    .child(div().flex_1().min_w_0().p(px(6.)).text_size(px(12.)).child(
                        if value.is_empty() {
                            "—".into()
                        } else {
                            value
                        },
                    )),
            );
        }
        if let Some(message) = sample.and_then(|sample| sample.diagnostic.as_ref()) {
            content = content.child(
                div()
                    .p(px(8.))
                    .text_color(theme.danger)
                    .child(message.clone()),
            );
        }
        panel = panel.child(content);

        if self.write_pending || self.write_draft.is_some() || self.can_write() {
            panel = panel.child(self.write_controls(theme, cx));
        }
        panel
    }

    fn write_controls(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let mut controls = column()
            .gap(px(6.))
            .p(px(8.))
            .flex_shrink_0()
            .bg(theme.muted)
            .border_t_1()
            .border_color(theme.border);
        if self.write_pending {
            return controls.child("等待设备写入回执…");
        }
        if let Some(draft) = &self.write_draft {
            controls = controls
                .child(if self.tag().is_some_and(|tag| tag.scaling.is_some()) {
                    "目标工程量"
                } else {
                    "目标值"
                })
                .child(Input::new(&self.write_input).small().disabled(self.busy))
                .child(
                    row()
                        .gap(px(5.))
                        .child(
                            self.button("检查并写入", Command::ConfirmWrite, cx)
                                .primary()
                                .disabled(!self.can_write()),
                        )
                        .child(self.button("取消", Command::CancelWrite, cx)),
                );
            if let Some(error) = &draft.error {
                controls = controls.child(div().text_color(theme.danger).child(error.clone()));
            }
            controls
        } else {
            controls.child(self.button("写入值", Command::EditWrite, cx))
        }
    }

    fn diagnostics(&self, theme: &Theme) -> Div {
        let mut events = column().id("events").flex_1().min_h_0().overflow_y_scroll();
        if self.events.is_empty() {
            events = events.child(
                div()
                    .p(px(8.))
                    .text_color(theme.muted_foreground)
                    .child("暂无运行记录"),
            );
        }
        for (time, message) in &self.events {
            events = events.child(
                row()
                    .min_h(px(23.))
                    .flex_shrink_0()
                    .px(px(9.))
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(theme.table_row_border)
                    .child(
                        div()
                            .w(px(104.))
                            .flex_shrink_0()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.muted_foreground)
                            .child(local_clock(*time)),
                    )
                    .child(div().min_w_0().truncate().child(message.clone())),
            );
        }
        column()
            .h(px(111.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme.border)
            .child(
                row()
                    .h(px(27.))
                    .flex_shrink_0()
                    .px(px(9.))
                    .gap(px(11.))
                    .bg(theme.muted)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("运行日志"))
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .text_size(px(11.))
                            .child("本地时间"),
                    ),
            )
            .child(events)
    }

    fn status_bar(&self, theme: &Theme) -> Div {
        let default = if self.busy {
            "正在等待操作完成…"
        } else if self.dirty {
            "项目有未保存的更改"
        } else {
            "就绪"
        };
        let detail = if self.busy || self.dirty || self.snapshot.message.is_empty() {
            default.to_owned()
        } else {
            self.snapshot.message.clone()
        };
        let last_good = self
            .snapshot
            .last_good
            .map(clock)
            .unwrap_or_else(|| "—".into());
        let (state, color) = if self.device().is_some() {
            self.device_status(theme)
        } else {
            ("未选择设备", theme.muted_foreground)
        };
        row()
            .h(px(26.))
            .flex_shrink_0()
            .bg(theme.muted)
            .border_t_1()
            .border_color(theme.border)
            .text_size(px(12.))
            .child(
                row()
                    .min_w(px(79.))
                    .h_full()
                    .px(px(9.))
                    .gap(px(6.))
                    .border_r_1()
                    .border_color(theme.border)
                    .text_color(color)
                    .child(div().size(px(6.)).rounded_full().bg(color))
                    .child(state),
            )
            .child(div().px(px(9.)).flex_1().min_w_0().truncate().child(detail))
            .child(status_cell(
                theme,
                if self.ua.url().is_some() {
                    "OPC UA 在线".into()
                } else {
                    "OPC UA 已停止".into()
                },
            ))
            .when(self.project.mqtt.is_some(), |bar| {
                bar.child(status_cell(theme, self.mqtt.label().to_owned()))
            })
            .child(status_cell(
                theme,
                format!("采集 {} 批", self.snapshot.batches),
            ))
            .child(status_cell(
                theme,
                format!("会话失败 {} 次", self.snapshot.failures),
            ))
            .child(status_cell(theme, format!("最近有效 {last_good} UTC")))
    }
}

fn status_cell(theme: &Theme, text: String) -> Div {
    row()
        .h_full()
        .px(px(9.))
        .flex_shrink_0()
        .border_l_1()
        .border_color(theme.border)
        .text_color(theme.muted_foreground)
        .child(text)
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dialogs = Root::render_dialog_layer(window, cx);
        let theme = cx.theme();
        column()
            .id("wirehub-workspace")
            .track_focus(&self.focus)
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(self.menus(theme))
            .child(self.toolbar(theme, cx))
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .child(self.explorer(theme, cx))
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .child(self.monitor(theme, cx)),
                    )
                    .child(self.inspector(theme, cx)),
            )
            .when(self.show_log, |view| view.child(self.diagnostics(theme)))
            .child(self.status_bar(theme))
            .children(dialogs)
    }
}
