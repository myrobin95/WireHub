mod tia;

use crate::workspace::Workspace;
use anyhow::{Context as _, Result, ensure};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, WindowExt,
    button::{Button, ButtonVariants as _},
    dialog::DialogButtonProps,
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::Path,
    sync::Arc,
};
use wirehub_core::{Access, DataType, DriverRegistry, Project, Tag, TagGroup};

use self::tia::read_tia_rows;

const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ROWS: usize = 25_000;

#[derive(Deserialize)]
struct TagImportRow {
    device_id: String,
    group: String,
    tag_name: String,
    address: String,
    data_type: DataType,
    access: Access,
    #[serde(default)]
    tag_id: Option<String>,
    #[serde(default)]
    scan_ms: Option<u64>,
    #[serde(default)]
    unit: String,
    #[serde(default)]
    description: String,
}

struct Preview {
    project: Project,
    devices: Vec<String>,
    added: usize,
    updated: usize,
    skipped: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportMode {
    Add,
    Skip,
    Update,
}

impl ImportMode {
    fn label(self) -> &'static str {
        match self {
            Self::Add => "新增独立 Tag",
            Self::Skip => "跳过同名",
            Self::Update => "更新唯一同名",
        }
    }
}

fn read_point_table(path: &Path, format: &str) -> Result<Vec<u8>> {
    let file = File::open(path)?;
    ensure!(
        file.metadata()?.len() <= MAX_FILE_BYTES,
        "{format} 文件超过 4 MiB"
    );
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_FILE_BYTES,
        "{format} 文件超过 4 MiB"
    );
    Ok(bytes)
}

fn read_rows(path: &Path) -> Result<Vec<TagImportRow>> {
    let bytes = read_point_table(path, "CSV")?;
    let mut csv = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(bytes.as_slice());
    let mut rows = Vec::new();
    for (index, row) in csv.deserialize::<TagImportRow>().enumerate() {
        ensure!(index < MAX_ROWS, "CSV 最多包含 {MAX_ROWS} 个点");
        rows.push(row.with_context(|| format!("CSV 第 {} 条记录", index + 1))?);
    }
    ensure!(!rows.is_empty(), "CSV 没有点位记录");
    Ok(rows)
}

/// Plan against a copy in file order so a later row sees the groups and names from earlier rows.
fn plan_preview(
    mut project: Project,
    rows: &[TagImportRow],
    registry: &DriverRegistry,
    mode: ImportMode,
) -> Result<Preview> {
    let mut locations = BTreeMap::new();
    for (channel_index, channel) in project.channels.iter().enumerate() {
        for (device_index, device) in channel.devices.iter().enumerate() {
            locations.insert(device.id.clone(), (channel_index, device_index));
        }
    }
    let mut drafts = BTreeMap::new();
    let mut devices = BTreeSet::new();
    let mut added = 0;
    let mut updated = 0;
    let mut skipped = 0;
    for (index, row) in rows.iter().enumerate() {
        let action = (|| {
            let &(channel, device) = locations
                .get(&row.device_id)
                .with_context(|| format!("未找到设备 {}", row.device_id))?;
            let draft = drafts.entry((channel, device)).or_insert_with(|| {
                DeviceDraft::new(std::mem::take(
                    &mut project.channels[channel].devices[device].groups,
                ))
            });
            draft.apply(row, mode)
        })()
        .with_context(|| format!("点表第 {} 条记录", index + 1))?;
        match action {
            RowAction::Added => added += 1,
            RowAction::Updated => updated += 1,
            RowAction::Skipped => {
                skipped += 1;
                continue;
            }
        }
        devices.insert(row.device_id.clone());
    }

    for ((channel, device), draft) in drafts {
        project.channels[channel].devices[device].groups = draft.into_groups();
    }
    project.validate(registry)?;
    Ok(Preview {
        project,
        devices: devices.into_iter().collect(),
        added,
        updated,
        skipped,
    })
}

enum RowAction {
    Added,
    Updated,
    Skipped,
}

type LogicalName = (String, String);

#[derive(Clone, Copy)]
struct TagPosition {
    group: usize,
    slot: usize,
}

struct GroupDraft {
    name: String,
    // Moving a tag leaves its slot empty until the plan is complete, preserving the positions
    // of other tags and their original order without shifting the entire group after each row.
    tags: Vec<Option<Tag>>,
}

#[derive(Default)]
struct DeviceDraft {
    groups: Vec<GroupDraft>,
    first_group_by_name: BTreeMap<String, usize>,
    tags_by_id: BTreeMap<String, TagPosition>,
    ids_by_name: BTreeMap<LogicalName, BTreeSet<String>>,
    changed_ids: BTreeSet<String>,
}

impl DeviceDraft {
    fn new(groups: Vec<TagGroup>) -> Self {
        let mut draft = Self::default();
        for group in groups {
            let group_index = draft.groups.len();
            draft
                .first_group_by_name
                .entry(group.name.clone())
                .or_insert(group_index);
            for (slot, tag) in group.tags.iter().enumerate() {
                draft.index_tag(
                    &group.name,
                    tag,
                    TagPosition {
                        group: group_index,
                        slot,
                    },
                );
            }
            draft.groups.push(GroupDraft {
                name: group.name,
                tags: group.tags.into_iter().map(Some).collect(),
            });
        }
        draft
    }

    fn index_tag(&mut self, group_name: &str, tag: &Tag, position: TagPosition) {
        self.tags_by_id.insert(tag.id.clone(), position);
        self.ids_by_name
            .entry((group_name.to_owned(), tag.name.clone()))
            .or_default()
            .insert(tag.id.clone());
    }

    fn apply(&mut self, row: &TagImportRow, mode: ImportMode) -> Result<RowAction> {
        ensure!(
            !row.group.is_empty() && !row.address.is_empty(),
            "组名和地址不能为空"
        );

        let logical_name = (row.group.clone(), row.tag_name.clone());
        let namesakes = self.ids_by_name.get(&logical_name);
        let existing_id = match (&row.tag_id, mode, namesakes) {
            (Some(id), _, _) => Some(id.as_str()),
            (None, ImportMode::Skip, Some(_)) => return Ok(RowAction::Skipped),
            (None, ImportMode::Update, Some(ids)) => {
                ensure!(
                    ids.len() == 1,
                    "同一设备和组内有多个同名 Tag，请填写 tag_id"
                );
                ids.first().map(String::as_str)
            }
            _ => None,
        };
        let existing_position = existing_id
            .map(|id| {
                self.tags_by_id
                    .get(id)
                    .copied()
                    .with_context(|| format!("更新的 Tag ID 不属于此设备：{id}"))
            })
            .transpose()?;

        let mut tag = Tag::new(
            row.tag_name.clone(),
            row.address.clone(),
            row.data_type,
            row.access,
        );
        tag.scan_ms = row.scan_ms;
        tag.unit = row.unit.clone();
        tag.description = row.description.clone();
        if let Some(position) = existing_position {
            let group = &mut self.groups[position.group];
            let old_tag = group.tags[position.slot]
                .take()
                .context("找不到待更新 Tag")?;
            ensure!(
                !self.changed_ids.contains(&old_tag.id),
                "重复更新 Tag：{}",
                old_tag.id
            );
            let old_name = (group.name.clone(), old_tag.name);
            if let std::collections::btree_map::Entry::Occupied(mut ids) =
                self.ids_by_name.entry(old_name)
            {
                ids.get_mut().remove(&old_tag.id);
                if ids.get().is_empty() {
                    ids.remove_entry();
                }
            }
            tag.id = old_tag.id;
            tag.scaling = old_tag.scaling;
        }

        // Updates in the same group keep their position. A move is appended to the target
        // group, matching the behavior of Device::put_tag for explicit ID edits.
        let position = match existing_position {
            Some(position) if self.groups[position.group].name == row.group => position,
            _ => {
                let group = match self.first_group_by_name.get(&row.group) {
                    Some(&group) => group,
                    None => {
                        let group = self.groups.len();
                        self.groups.push(GroupDraft {
                            name: row.group.clone(),
                            tags: Vec::new(),
                        });
                        self.first_group_by_name.insert(row.group.clone(), group);
                        group
                    }
                };
                let slot = self.groups[group].tags.len();
                self.groups[group].tags.push(None);
                TagPosition { group, slot }
            }
        };
        self.changed_ids.insert(tag.id.clone());
        self.index_tag(&row.group, &tag, position);
        self.groups[position.group].tags[position.slot] = Some(tag);

        if existing_position.is_some() {
            Ok(RowAction::Updated)
        } else {
            Ok(RowAction::Added)
        }
    }

    fn into_groups(self) -> Vec<TagGroup> {
        self.groups
            .into_iter()
            .map(|group| TagGroup {
                name: group.name,
                tags: group.tags.into_iter().flatten().collect(),
            })
            .collect()
    }
}

impl Workspace {
    pub(crate) fn import_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择 CSV 点表或 TIA Portal Openness XML".into()),
        });
        let handle = window.window_handle();
        let project = Arc::new(self.project.clone());
        let selected_device = self.selected_device.clone();
        let registry = self.registry.clone();
        cx.spawn(async move |owner, cx| {
            let result: Result<Option<ImportPanel>> = async {
                let Some(path) = picker.await??.and_then(|paths| paths.into_iter().next()) else {
                    return Ok(None);
                };
                cx.background_executor()
                    .spawn(async move {
                        let source = ImportSource::from_path(&path);
                        let rows = Arc::<[TagImportRow]>::from(match source {
                            ImportSource::Csv => read_rows(&path)?,
                            ImportSource::TiaXml => {
                                read_tia_rows(&path, &project, &selected_device)?
                            }
                        });
                        let mode = source.modes()[0];
                        let preview = plan_preview((*project).clone(), &rows, &registry, mode);
                        Ok(Some(ImportPanel {
                            project,
                            rows,
                            registry,
                            source,
                            mode,
                            preview: Some(preview),
                            apply_error: None,
                        }))
                    })
                    .await
            }
            .await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = owner.update(cx, |workspace, cx| {
                    match result {
                        Ok(Some(panel)) => show_preview(panel, window, cx),
                        Ok(None) => workspace.busy = false,
                        Err(error) => {
                            workspace.busy = false;
                            let message = format!("{error:#}");
                            workspace.log(format!("点表导入失败 · {message}"));
                            window.open_dialog(cx, move |dialog, _, _| {
                                dialog.title("点表导入失败").alert().child(message.clone())
                            });
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }
}

#[derive(Clone, Copy)]
enum ImportSource {
    Csv,
    TiaXml,
}

impl ImportSource {
    fn from_path(path: &Path) -> Self {
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
        {
            Self::TiaXml
        } else {
            Self::Csv
        }
    }

    fn modes(self) -> &'static [ImportMode] {
        match self {
            Self::Csv => &[ImportMode::Add, ImportMode::Skip, ImportMode::Update],
            Self::TiaXml => &[ImportMode::Skip, ImportMode::Add],
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::TiaXml => "TIA Portal XML",
        }
    }
}

struct ImportPanel {
    project: Arc<Project>,
    rows: Arc<[TagImportRow]>,
    registry: DriverRegistry,
    source: ImportSource,
    mode: ImportMode,
    preview: Option<Result<Preview>>,
    apply_error: Option<String>,
}

impl ImportPanel {
    fn select_mode(&mut self, mode: ImportMode, cx: &mut Context<Self>) {
        if self.mode == mode || self.preview.is_none() {
            return;
        }
        self.mode = mode;
        self.preview = None;
        self.apply_error = None;
        let project = self.project.clone();
        let rows = self.rows.clone();
        let registry = self.registry.clone();
        cx.spawn(async move |entity, cx| {
            let preview = cx
                .background_executor()
                .spawn(async move { plan_preview((*project).clone(), &rows, &registry, mode) })
                .await;
            let _ = entity.update(cx, |panel, cx| {
                panel.preview = Some(preview);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply(&mut self, owner: &WeakEntity<Workspace>, cx: &mut Context<Self>) -> bool {
        let Some(Ok(preview)) = &self.preview else {
            return false;
        };
        let result = owner.update(cx, |workspace, cx| {
            if preview.devices.is_empty() {
                workspace.log("点表中的点位均已跳过");
                return Ok(());
            }
            workspace.apply_project_edit(
                preview.project.clone(),
                &preview.devices,
                None,
                &format!(
                    "{} Tag 已导入 · {} · 新增 {} · 更新 {} · 跳过 {}",
                    self.source.name(),
                    self.mode.label(),
                    preview.added,
                    preview.updated,
                    preview.skipped
                ),
                cx,
            )
        });
        match result {
            Ok(Err(error)) => {
                self.apply_error = Some(format!("点表导入失败 · {error:#}"));
                cx.notify();
                false
            }
            _ => true,
        }
    }
}

impl Render for ImportPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pending = self.preview.is_none();
        let choices =
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .children(self.source.modes().iter().copied().map(|mode| {
                    let button = Button::new(mode.label())
                        .label(mode.label())
                        .disabled(pending)
                        .on_click(cx.listener(move |panel, _, _, cx| panel.select_mode(mode, cx)));
                    if self.mode == mode {
                        button.primary()
                    } else {
                        button.outline()
                    }
                }));
        let status = match &self.preview {
            None => div().child("正在验证预览…"),
            Some(Ok(preview)) => div().child(format!(
                "影响 {} 台设备，新增 {} 个 Tag，更新 {} 个 Tag，跳过 {} 个 Tag。",
                preview.devices.len(),
                preview.added,
                preview.updated,
                preview.skipped
            )),
            Some(Err(error)) => div()
                .text_color(cx.theme().danger)
                .child(format!("{error:#}")),
        };
        let instructions = match self.source {
            ImportSource::Csv => "填写 Tag ID 时按 ID 更新。同名按设备、完整点组及 Tag 名称匹配。",
            ImportSource::TiaXml => "变量表名用作点组。新点均为只读，已有点保留原配置。",
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(choices)
            .child(format!("当前策略 · {}", self.mode.label()))
            .child(instructions)
            .child(status)
            .children(
                self.apply_error
                    .as_ref()
                    .map(|error| div().text_color(cx.theme().danger).child(error.clone())),
            )
    }
}

fn show_preview(panel: ImportPanel, window: &mut Window, cx: &mut Context<Workspace>) {
    let owner = cx.weak_entity();
    let title = format!("{} Tag 导入预览", panel.source.name());
    let panel = cx.new(|_| panel);
    window.open_dialog(cx, move |dialog, _, _| {
        let panel_for_ok = panel.clone();
        let owner_for_ok = owner.clone();
        let owner_for_close = owner.clone();
        dialog
            .title(title.clone())
            .width(px(550.))
            .confirm()
            .button_props(
                DialogButtonProps::default()
                    .ok_text("导入")
                    .cancel_text("取消"),
            )
            .child(panel.clone())
            .on_ok(move |_, _, cx| {
                panel_for_ok.update(cx, |panel, cx| panel.apply(&owner_for_ok, cx))
            })
            .on_close(move |_, _, cx| {
                // Keep the project snapshot stable until the user confirms or dismisses it.
                let _ = owner_for_close.update(cx, |workspace, cx| {
                    workspace.busy = false;
                    cx.notify();
                });
            })
    });
}

#[cfg(test)]
mod tests {
    use super::{ImportMode, Preview, plan_preview, read_rows, read_tia_rows};
    use anyhow::Result;
    use std::path::Path;
    use wirehub_core::{
        Access, DataType, DriverRegistry, LinearScaling, Project, ScalingMethod, Tag,
    };

    fn read_preview(
        file: &Path,
        project: Project,
        registry: &DriverRegistry,
        mode: ImportMode,
    ) -> Result<Preview> {
        plan_preview(project, &read_rows(file)?, registry, mode)
    }

    #[test]
    fn csv_preview_preserves_original_and_requires_explicit_id_for_update() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples");
        let mut registry = DriverRegistry::default();
        registry.register(wirehub_modbus::ModbusTcp)?;
        let mut project = Project::load(&root.join("modbus-tcp.wirehub.json"), &registry)?;
        let counter = project.channels[0].devices[0]
            .groups
            .iter_mut()
            .flat_map(|group| &mut group.tags)
            .find(|tag| tag.id == "mb.counter")
            .unwrap();
        let scale = LinearScaling {
            method: ScalingMethod::Linear,
            output_type: DataType::Double,
            raw_low: 0.,
            raw_high: 1000.,
            engineering_low: 0.,
            engineering_high: 100.,
            clamp_low: false,
            clamp_high: false,
        };
        counter.scaling = Some(scale);
        let preview = read_preview(
            &root.join("modbus-tags.csv"),
            project.clone(),
            &registry,
            ImportMode::Add,
        )?;
        assert_eq!((preview.added, preview.updated), (1, 1));
        let original = &project.channels[0].devices[0];
        let updated = &preview.project.channels[0].devices[0];
        assert_eq!(updated.tags().count(), original.tags().count() + 1);
        assert!(
            updated.tags().any(|tag| tag.id == "mb.counter"
                && tag.unit == "次"
                && tag.scaling == Some(scale))
        );
        assert!(
            original
                .tags()
                .any(|tag| tag.id == "mb.counter" && tag.unit.is_empty())
        );

        let dir = tempfile::tempdir()?;
        let invalid = dir.path().join("invalid.csv");
        std::fs::write(
            &invalid,
            "device_id,group,tag_name,address,data_type,access,tag_id\nmodbus-tcp-01,Points,Counter,holding:0,UInt32,ReadOnly,missing-id\n",
        )?;
        assert!(read_preview(&invalid, project, &registry, ImportMode::Add).is_err());
        Ok(())
    }

    #[test]
    fn csv_modes_match_exact_device_group_path_and_name() -> Result<()> {
        let (project, registry) = scaled_project()?;
        let dir = tempfile::tempdir()?;
        let fixture = dir.path().join("conflicts.csv");
        std::fs::write(
            &fixture,
            concat!(
                "device_id,group,tag_name,address,data_type,access,tag_id,unit\n",
                "modbus-tcp-01,生产/线一,计数,holding:2,UInt32,ReadOnly,,套\n",
                "modbus-tcp-01,生产/线二,计数,holding:0,UInt32,ReadOnly,,件\n",
                "modbus-tcp-01,生产/线一,COUNTER,holding:0,UInt32,ReadOnly,,件\n",
                "modbus-tcp-01,生产/线一,Counter,holding:0,UInt32,ReadOnly,,件\n",
                "modbus-tcp-02,生产/线一,计数,holding:0,UInt32,ReadOnly,,件\n",
            ),
        )?;
        for (mode, expected) in [
            (ImportMode::Add, (5, 0, 0)),
            (ImportMode::Skip, (4, 0, 1)),
            (ImportMode::Update, (4, 1, 0)),
        ] {
            let preview = read_preview(&fixture, project.clone(), &registry, mode)?;
            assert_eq!((preview.added, preview.updated, preview.skipped), expected);
            let original = project.channels[0].devices[0]
                .tags()
                .find(|tag| tag.id == "mb.counter")
                .unwrap();
            let imported = preview.project.channels[0].devices[0]
                .tags()
                .find(|tag| tag.id == "mb.counter")
                .unwrap();
            assert_eq!(imported.scaling, original.scaling);
            if mode == ImportMode::Update {
                assert_eq!((&*imported.address, &*imported.unit), ("holding:2", "套"));
            } else {
                assert_eq!((&*imported.address, &*imported.unit), ("holding:0", ""));
            }
        }
        Ok(())
    }

    #[test]
    fn csv_update_refuses_ambiguous_matches_and_explicit_id_still_wins() -> Result<()> {
        let (mut project, registry) = scaled_project()?;
        let device = &mut project.channels[0].devices[0];
        let alias = Tag::new(
            "计数".into(),
            "holding:2".into(),
            DataType::UInt32,
            Access::ReadOnly,
        );
        let alias_id = alias.id.clone();
        device.put_tag("生产/线一", alias);
        let dir = tempfile::tempdir()?;
        let fixture = dir.path().join("ambiguous.csv");
        let header = "device_id,group,tag_name,address,data_type,access,tag_id\n";
        let row = "modbus-tcp-01,生产/线一,计数,holding:4,UInt32,ReadOnly,";
        std::fs::write(&fixture, format!("{header}{row}\n"))?;
        let Err(error) = read_preview(&fixture, project.clone(), &registry, ImportMode::Update)
        else {
            anyhow::bail!("同一组内存在同名点，不能隐式更新");
        };
        assert!(format!("{error:#}").contains("tag_id"));
        let skipped = read_preview(&fixture, project.clone(), &registry, ImportMode::Skip)?;
        assert_eq!((skipped.added, skipped.updated, skipped.skipped), (0, 0, 1));
        assert!(skipped.devices.is_empty());
        std::fs::write(&fixture, format!("{header}{row}{alias_id}\n"))?;
        let explicit = read_preview(&fixture, project, &registry, ImportMode::Skip)?;
        assert_eq!(
            (explicit.added, explicit.updated, explicit.skipped),
            (0, 1, 0)
        );
        Ok(())
    }

    #[test]
    fn csv_repeated_rows_skip_or_abort_without_overwriting() -> Result<()> {
        let (project, registry) = scaled_project()?;
        let dir = tempfile::tempdir()?;
        let fixture = dir.path().join("repeated.csv");
        std::fs::write(
            &fixture,
            concat!(
                "device_id,group,tag_name,address,data_type,access\n",
                "modbus-tcp-01,生产/线二,新增,holding:2,UInt16,ReadOnly\n",
                "modbus-tcp-01,生产/线二,新增,holding:4,UInt16,ReadOnly\n",
            ),
        )?;
        let skipped = read_preview(&fixture, project.clone(), &registry, ImportMode::Skip)?;
        assert_eq!((skipped.added, skipped.updated, skipped.skipped), (1, 0, 1));
        assert!(
            skipped.project.channels[0].devices[0]
                .tags()
                .any(|tag| { tag.name == "新增" && tag.address == "holding:2" })
        );
        assert!(read_preview(&fixture, project, &registry, ImportMode::Update).is_err());
        Ok(())
    }

    #[test]
    fn explicit_move_updates_group_matching_for_the_next_row() -> Result<()> {
        let (project, registry) = scaled_project()?;
        let dir = tempfile::tempdir()?;
        let fixture = dir.path().join("move.csv");
        std::fs::write(
            &fixture,
            concat!(
                "device_id,group,tag_name,address,data_type,access,tag_id\n",
                "modbus-tcp-01,生产/线二,计数,holding:2,UInt32,ReadOnly,mb.counter\n",
                "modbus-tcp-01,生产/线一,计数,holding:4,UInt32,ReadOnly,\n",
            ),
        )?;
        let preview = read_preview(&fixture, project, &registry, ImportMode::Update)?;
        assert_eq!((preview.added, preview.updated, preview.skipped), (1, 1, 0));
        let groups = &preview.project.channels[0].devices[0].groups;
        assert_eq!(groups[0].name, "生产/线一");
        assert_eq!(groups[0].tags[0].id, "mb.status");
        assert_eq!(groups[0].tags[1].id, "mb.pressure");
        let added = &groups[0].tags[2];
        assert_eq!(added.address, "holding:4");
        assert_ne!(added.id, "mb.counter");
        assert!(added.scaling.is_none());
        assert_eq!(groups[1].name, "生产/线二");
        let moved = &groups[1].tags[0];
        assert_eq!(moved.id, "mb.counter");
        assert_eq!(moved.address, "holding:2");
        assert!(moved.scaling.is_some());
        Ok(())
    }

    #[test]
    fn tia_preview_imports_read_only_tags_and_preserves_existing_matches() -> Result<()> {
        let (project, registry) = s7_project()?;
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/siemens-tia-tags.xml");
        let rows = read_tia_rows(&fixture, &project, "s7-1")?;
        let preview = plan_preview(project.clone(), &rows, &registry, ImportMode::Skip)?;

        assert_eq!((preview.added, preview.updated, preview.skipped), (2, 0, 1));
        assert_eq!(preview.devices, ["s7-1"]);
        assert_eq!(project.channels[0].devices[0].tags().count(), 1);
        assert!(preview.project.channels[0].devices[1].groups.is_empty());
        let group = &preview.project.channels[0].devices[0].groups[0];
        assert_eq!(group.name, "输送线");
        assert_eq!(group.tags[0].address, "%M0.1");
        assert_eq!(group.tags[0].access, Access::ReadWrite);
        assert_eq!(group.tags[1].address, "%IW10");
        assert_eq!(group.tags[1].data_type, DataType::Int16);
        assert_eq!(group.tags[1].description, "入口传感器");
        assert_eq!(group.tags[1].access, Access::ReadOnly);
        assert_eq!(group.tags[2].data_type, DataType::Float);
        assert_eq!(group.tags[2].access, Access::ReadOnly);

        let folder = tempfile::tempdir()?;
        let saved_path = folder.path().join("imported.wirehub.json");
        preview.project.save(&saved_path, &registry)?;
        let reopened = Project::load(&saved_path, &registry)?;
        let saved_rows = read_tia_rows(&fixture, &reopened, "s7-1")?;
        let repeat = plan_preview(reopened, &saved_rows, &registry, ImportMode::Skip)?;
        assert_eq!((repeat.added, repeat.updated, repeat.skipped), (0, 0, 3));
        Ok(())
    }

    #[test]
    fn tia_import_rejects_wrong_targets_bad_types_addresses_and_document_types() -> Result<()> {
        let (project, registry) = s7_project()?;
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("tags.xml");
        let fixture = include_str!("../../examples/siemens-tia-tags.xml");
        std::fs::write(&file, fixture)?;
        let error = read_tia_rows(&file, &project, "missing").err().unwrap();
        assert!(format!("{error:#}").contains("Siemens S7"));

        let (modbus_project, _) = scaled_project()?;
        let error = read_tia_rows(&file, &modbus_project, "modbus-tcp-01")
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("Siemens S7"));

        std::fs::write(
            &file,
            fixture.replace("<DataTypeName>Real", "<DataTypeName>LReal"),
        )?;
        let error = read_tia_rows(&file, &project, "s7-1").err().unwrap();
        assert!(format!("{error:#}").contains("LReal"));

        std::fs::write(&file, fixture.replace("%IW10", "%IB10"))?;
        let rows = read_tia_rows(&file, &project, "s7-1")?;
        let error = plan_preview(project.clone(), &rows, &registry, ImportMode::Skip)
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("%IB10"));
        assert_eq!(project.channels[0].devices[0].tags().count(), 1);

        std::fs::write(
            &file,
            fixture.replace(
                "<Document>",
                "<!DOCTYPE Document [<!ENTITY sample 'value'>]><Document>",
            ),
        )?;
        let error = read_tia_rows(&file, &project, "s7-1").err().unwrap();
        assert!(format!("{error:#}").contains("XML"));
        Ok(())
    }

    fn s7_project() -> Result<(Project, DriverRegistry)> {
        let mut registry = DriverRegistry::default();
        registry.register(wirehub_modbus::ModbusTcp)?;
        registry.register(wirehub_s7::SiemensS7)?;
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/modbus-tcp.wirehub.json");
        let mut project = Project::load(&path, &registry)?;
        let channel = &mut project.channels[0];
        channel.driver = "siemens-s7".into();
        channel.parameters.clear();
        let device = &mut channel.devices[0];
        device.id = "s7-1".into();
        device.address = "127.0.0.1:102".into();
        device.parameters.clear();
        device.groups.clear();
        device.put_tag(
            "输送线",
            Tag::new(
                "运行".into(),
                "%M0.1".into(),
                DataType::Bool,
                Access::ReadWrite,
            ),
        );
        let mut second = device.clone();
        second.id = "s7-2".into();
        second.groups.clear();
        channel.devices.push(second);
        Ok((project, registry))
    }

    fn scaled_project() -> Result<(Project, DriverRegistry)> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples");
        let mut registry = DriverRegistry::default();
        registry.register(wirehub_modbus::ModbusTcp)?;
        let mut project = Project::load(&root.join("modbus-tcp.wirehub.json"), &registry)?;
        let channel = &mut project.channels[0];
        let mut second = channel.devices[0].clone();
        second.id = "modbus-tcp-02".into();
        second.groups.clear();
        channel.devices.push(second);
        let group = &mut channel.devices[0].groups[0];
        group.name = "生产/线一".into();
        group
            .tags
            .iter_mut()
            .find(|tag| tag.id == "mb.counter")
            .unwrap()
            .scaling = Some(LinearScaling {
            method: ScalingMethod::Linear,
            output_type: DataType::Double,
            raw_low: 0.,
            raw_high: 1000.,
            engineering_low: 0.,
            engineering_high: 100.,
            clamp_low: false,
            clamp_high: false,
        });
        Ok((project, registry))
    }
}
