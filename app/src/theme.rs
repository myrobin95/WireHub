use gpui::{App, Window, px, rgb};
use gpui_component::{Theme, ThemeMode};

/// Apply one Windows-style palette to the workspace and the Longbridge controls it hosts.
pub fn apply(mode: ThemeMode, window: Option<&mut Window>, cx: &mut App) {
    Theme::change(mode, window, cx);
    let theme = Theme::global_mut(cx);
    let dark = mode.is_dark();
    theme.font_family = "Segoe UI".into();
    theme.font_size = px(13.);
    theme.mono_font_family = "Consolas".into();
    theme.radius = px(2.);
    theme.radius_lg = px(4.);
    theme.shadow = false;

    let color = |light, night| rgb(if dark { night } else { light }).into();
    theme.background = color(0xffffff, 0x202020);
    theme.foreground = color(0x1c1c1c, 0xf2f2f2);
    theme.muted = color(0xf4f4f4, 0x282828);
    theme.muted_foreground = color(0x50575f, 0xb8c1cb);
    theme.border = color(0xc8cbd0, 0x51555b);
    theme.input = color(0x858b93, 0x7a838d);
    theme.primary = color(0x005a9e, 0x69b9fc);
    theme.primary_foreground = color(0xffffff, 0x142333);
    theme.primary_hover = color(0x006bb4, 0x85c7ff);
    theme.primary_active = color(0x004578, 0x50a8ed);
    theme.ring = color(0x006bb4, 0x85c7ff);
    theme.accent = color(0xe8f3fb, 0x223950);
    theme.accent_foreground = theme.foreground;
    theme.selection = color(0xaed9f6, 0x35566e);
    theme.secondary = color(0xf7f7f7, 0x303030);
    theme.secondary_foreground = theme.foreground;
    theme.secondary_hover = theme.accent;
    theme.secondary_active = theme.selection;

    theme.list = theme.background;
    theme.list_hover = theme.accent;
    theme.list_active = color(0xd8ebfa, 0x2b4560);
    theme.list_active_border = color(0x89bce3, 0x5c8fb8);
    theme.table = theme.background;
    theme.table_head = color(0xf1f1f1, 0x2b2b2b);
    theme.table_head_foreground = theme.foreground;
    theme.table_even = color(0xf8f9fa, 0x242424);
    theme.table_hover = theme.accent;
    // GPUI Component 0.5.1 paints selection over the cells. A translucent fill
    // keeps the text visible in both themes.
    theme.table_active = color(0x8bc7f3, 0x459ce2).opacity(0.26);
    theme.table_active_border = theme.list_active_border;
    theme.table_row_border = color(0xdde1e6, 0x404347);
    theme.description_list_label = theme.muted;
    theme.description_list_label_foreground = theme.muted_foreground;

    theme.success = color(0x107c41, 0x70d8a5);
    theme.warning = color(0x895400, 0xffcb7b);
    theme.danger = color(0xb42318, 0xff9d96);
}
