//! What this application is: its version and what it runs on, for reports, and where to find out more.

use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    div, img, rems,
};

use super::{guide, updates};
use crate::{actions::perform, actions::registry, icons::IconName};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const PROJECT: &str = "https://github.com/wangwanjie/GitXium";
/// Where a problem is reported. The page offers a form for each kind.
pub const REPORT: &str = "https://github.com/wangwanjie/GitXium/issues/new/choose";
const WEBSITE: &str = "https://gitxium.vanjay.cn";

struct About {
    /// Git's version, once it is known. Asking for it starts a program.
    git: Option<String>,
    /// What draws the window.
    graphics: Option<String>,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let graphics = window.gpu_specs().map(|specs| specs.device_name);
    let view = cx.new(|cx| About::new(graphics, cx));
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(30.).to_pixels(window.rem_size()))
            .child(view.clone())
    });
}

fn system() -> String {
    let name = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    };
    format!("{name} ({})", std::env::consts::ARCH)
}

impl About {
    fn new(graphics: Option<String>, cx: &mut Context<Self>) -> Self {
        let asked = cx.background_spawn(async { gitxium_core::runner::git_version() });
        cx.spawn(async move |this, cx| {
            let version = asked.await;
            let _ = this.update(cx, |this, cx| {
                this.git = version.map(|(major, minor)| format!("{major}.{minor}"));
                cx.notify();
            });
        })
        .detach();
        Self { git: None, graphics }
    }

    /// Names and values. The names stay English in a report, so that whoever reads it understands them.
    fn facts(&self) -> Vec<(String, &'static str, String)> {
        let known =
            |name: String, plain, value: &Option<String>| value.clone().map(|value| (name, plain, value));
        let system = Some((t!("app.about.system"), "System", system()));
        let git = known(t!("app.about.git"), "Git", &self.git);
        // Not every system tells
        let graphics = known(t!("app.about.graphics"), "Graphics", &self.graphics);
        [system, git, graphics].into_iter().flatten().collect()
    }

    fn report(&self) -> String {
        let facts = self.facts();
        let lines = facts.iter().map(|(_, name, value)| format!("\n{name}: {value}"));
        format!("GitXium {VERSION}{}", lines.collect::<String>())
    }
}

fn link(id: &'static str, icon: IconName, label: String, address: String) -> Button {
    let shown: SharedString = address.clone().into();
    Button::new(id)
        .ghost()
        .small()
        .icon(Icon::new(icon))
        .label(label)
        .tooltip(shown)
        .on_click(move |_, _, cx| crate::hosting::open(&address, cx))
}

impl Render for About {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let version: SharedString = t!("app.about.version", version = VERSION).into();
        let checked = updates::last_checked(cx);
        let facts = self.facts().into_iter().map(|(name, _, value)| {
            h_flex()
                .gap_3()
                .child(
                    div()
                        .w(rems(6.))
                        .flex_none()
                        .text_color(theme.muted_foreground)
                        .child(name),
                )
                .child(div().flex_1().min_w_0().truncate().child(value))
        });
        let head = v_flex()
            .items_center()
            .gap_1()
            .pt_2()
            .child(img(updates::ICON.clone()).size(rems(5.5)))
            .child(div().pt_2().text_2xl().font_semibold().child("GitXium"))
            .child(
                div()
                    .id("about-version")
                    .test_support()
                    .aria_label(version.clone())
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(version),
            )
            .child(div().pt_1().text_center().text_sm().child(t!("app.about.what")));
        let update = v_flex()
            .items_center()
            .gap_1()
            .child(
                Button::new("about-updates")
                    .small()
                    .outline()
                    .label(t!("update.check"))
                    .on_click(|_, window, cx| {
                        window.close_dialog(cx);
                        perform(&registry::CHECK_UPDATES, None, window, cx);
                    }),
            )
            .children(checked.map(|text| div().text_xs().text_color(theme.muted_foreground).child(text)));
        let details = v_flex()
            .gap_1p5()
            .p_3()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .text_sm()
            .children(facts)
            .child(
                h_flex().justify_end().child(
                    Button::new("about-copy")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(IconName::Copy))
                        .label(t!("app.about.copy"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(this.report()));
                            crate::hosting::copied(window, cx);
                        })),
                ),
            );
        let links = h_flex()
            .flex_wrap()
            .justify_center()
            .gap_1()
            .child(
                Button::new("about-guide")
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::BookOpen))
                    .label(t!("guide.title"))
                    .on_click(|_, window, cx| {
                        window.close_dialog(cx);
                        window.defer(cx, guide::open);
                    }),
            )
            .child(link(
                "about-website",
                IconName::Globe,
                t!("app.about.website"),
                WEBSITE.into(),
            ))
            .child(link(
                "about-source",
                IconName::CodeXml,
                t!("app.about.source"),
                PROJECT.into(),
            ))
            .child(link(
                "about-news",
                IconName::Sparkles,
                t!("update.whats_new"),
                format!("{PROJECT}/releases/tag/v{VERSION}"),
            ))
            .child(link(
                "about-report",
                IconName::Bug,
                t!("app.about.report"),
                REPORT.into(),
            ));
        v_flex()
            .id("about")
            .test_support()
            .gap_5()
            .child(head)
            .child(update)
            .child(details)
            .child(links)
            .child(
                v_flex()
                    .items_center()
                    .gap_0p5()
                    .text_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t!("app.about.licence"))
                    .child(t!("app.about.thanks")),
            )
    }
}
