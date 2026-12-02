use crate::{context_actions::ContextActions, workspace::Workspace};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme,
    menu::{ContextMenuExt, PopupMenu},
    table::{Column, TableDelegate, TableState},
};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use wirehub_core::{Device, DeviceSnapshot, Quality, Tag};

pub struct TagTable {
    columns: [Column; 6],
    owner: WeakEntity<Workspace>,
    device_id: Option<String>,
    tags: Vec<Tag>,
    visible: Vec<usize>,
    filter: String,
    snapshot: Arc<DeviceSnapshot>,
}

impl TagTable {
    pub fn new(owner: WeakEntity<Workspace>) -> Self {
        let column = |key, name, width| {
            Column::new(key, name)
                .width(px(width))
                .movable(false)
                .selectable(false)
        };
        Self {
            columns: [
                column("name", "Tag 名称", 140.),
                column("address", "地址", 110.),
                column("value", "当前值", 82.),
                column("quality", "质量", 80.),
                column("unit", "单位", 52.),
                column("time", "更新时间 · UTC", 112.),
            ],
            owner,
            device_id: None,
            tags: Vec::new(),
            visible: Vec::new(),
            filter: String::new(),
            snapshot: Arc::default(),
        }
    }
    pub fn set_device(&mut self, device: Option<&Device>) {
        self.device_id = device.map(|device| device.id.clone());
        self.tags = device.into_iter().flat_map(Device::tags).cloned().collect();
        self.filter_rows();
    }

    pub fn update_samples(&mut self, snapshot: Arc<DeviceSnapshot>) {
        self.snapshot = snapshot;
    }

    pub fn tag_id(&self, row: usize) -> Option<&str> {
        self.visible
            .get(row)
            .map(|index| self.tags[*index].id.as_str())
    }

    pub fn row_for(&self, id: &str) -> Option<usize> {
        self.visible
            .iter()
            .position(|index| self.tags[*index].id == id)
    }

    pub fn set_filter(&mut self, text: &str) {
        self.filter = text.trim().to_lowercase();
        self.filter_rows();
    }

    fn filter_rows(&mut self) {
        self.visible = self
            .tags
            .iter()
            .enumerate()
            .filter_map(|(index, tag)| {
                let matches = self.filter.is_empty()
                    || tag.name.to_lowercase().contains(&self.filter)
                    || tag.address.to_lowercase().contains(&self.filter);
                matches.then_some(index)
            })
            .collect();
    }
}

impl TableDelegate for TagTable {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }
    fn rows_count(&self, _: &App) -> usize {
        self.visible.len()
    }
    fn column(&self, index: usize, _: &App) -> &Column {
        &self.columns[index]
    }

    fn context_menu(
        &mut self,
        row: usize,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let (Some(device_id), Some(tag_id)) = (&self.device_id, self.tag_id(row)) else {
            return menu;
        };
        ContextActions::tag(self.owner.clone(), device_id, tag_id).tag_menu(menu, cx)
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let tag = &self.tags[self.visible[row]];
        let sample = self.snapshot.samples.get(&tag.id);
        let theme = cx.theme();
        let mut cell = div().truncate();
        let text = match column {
            0 => tag.name.clone(),
            1 => tag.address.clone(),
            2 => sample
                .and_then(|sample| sample.value.as_ref())
                .map(ToString::to_string)
                .unwrap_or_else(|| "—".into()),
            3 => {
                let (label, color) = match sample.map(|sample| sample.quality) {
                    Some(Quality::Good) => ("Good", theme.success),
                    Some(Quality::Uncertain) => ("Uncertain", theme.warning),
                    Some(Quality::Bad) => ("Bad", theme.danger),
                    None => ("等待", theme.muted_foreground),
                };
                cell = cell.text_color(color);
                label.into()
            }
            4 => tag.unit.clone(),
            _ => sample
                .map(|sample| clock(sample.source_timestamp.unwrap_or(sample.server_timestamp)))
                .unwrap_or_else(|| "—".into()),
        };
        cell.when(matches!(column, 2 | 5), |cell| {
            cell.font_family(theme.mono_font_family.clone())
        })
        .child(text)
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let actions = self
            .device_id
            .as_ref()
            .map(|id| ContextActions::device(self.owner.clone(), id, None));
        div().id("tag-table-empty").size_full().child(
            div()
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_color(cx.theme().muted_foreground)
                .child(if self.tags.is_empty() {
                    "当前设备没有 Tag"
                } else {
                    "没有匹配的 Tag"
                })
                .context_menu(move |menu, _, cx| match &actions {
                    Some(actions) => actions.tag_section_menu(menu, cx),
                    None => menu,
                }),
        )
    }
}

pub fn clock(time: SystemTime) -> String {
    let ms = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        % 86_400_000;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}
