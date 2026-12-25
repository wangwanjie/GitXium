//! The part of the settings that belongs to Git and is stored in the user's own Git configuration.

use gitxium_core::{
    Result,
    preferences::{GlobalConfig, Preferences},
    runner::check_git,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, WeakEntity, Window,
    component::{
        Disableable as _,
        menu::{DropdownMenu as _, PopupMenuItem},
        switch::Switch,
    },
};

use super::parts::{Row, small};
use crate::{
    dialogs::{self, Field, Prompt, prompt},
    settings::{KnownIdentity, update_settings},
    state::Load,
};

/// Names usual for the first branch; any other can be entered.
const BRANCHES: [&str; 3] = ["main", "master", "trunk"];

pub struct GitSettings {
    values: Load<Preferences>,
    version: Load<String>,
    /// One change after the other: Git refuses to write its settings twice at a time.
    writing: bool,
}

fn config(cx: &App) -> GlobalConfig {
    // Tests must not touch the settings of whoever runs them
    if cfg!(test) {
        let dir = cx.global::<crate::settings::AppSettings>().dir();
        return GlobalConfig::at(dir.join("gitconfig"));
    }
    GlobalConfig::of_user()
}

impl GitSettings {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            values: Load::default(),
            version: Load::default(),
            writing: false,
        };
        this.read(cx);
        let generation = this.version.begin();
        let version = cx.background_spawn(async { check_git() });
        cx.spawn(async move |this, cx| {
            let version = version.await;
            let _ = this.update(cx, |this, cx| {
                this.version.finish(generation, version);
                cx.notify();
            });
        })
        .detach();
        this
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let generation = self.values.begin();
        let config = config(cx);
        let values = cx.background_spawn(async move { config.read() });
        cx.spawn(async move |this, cx| {
            let values = values.await;
            let _ = this.update(cx, |this, cx| {
                this.values.finish(generation, values);
                cx.notify();
            });
        })
        .detach();
    }

    /// Changes something in the background and shows what is set afterwards, also when that failed.
    fn write(
        &mut self,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
        change: impl FnOnce(&GlobalConfig) -> Result<()> + Send + 'static,
        then: impl FnOnce(&mut App) + 'static,
    ) {
        if self.writing {
            return;
        }
        self.writing = true;
        cx.notify();
        let config = config(cx);
        let written = cx.background_spawn(async move { change(&config) });
        cx.spawn(async move |this, cx| {
            let written = written.await;
            let _ = this.update(cx, |this, cx| {
                this.writing = false;
                this.read(cx);
                cx.notify();
            });
            match written {
                Ok(()) => {
                    cx.update(then);
                }
                Err(error) => {
                    let _ = window.update(cx, |_, window, cx| dialogs::show_error(error, window, cx));
                }
            }
        })
        .detach();
    }

    fn busy(&self) -> bool {
        self.writing || self.values.value.is_none()
    }

    /// What is wrong with the user's Git or its settings, or else which Git is in use.
    pub fn note(&self) -> String {
        if let Some(error) = self.version.error.as_ref().or(self.values.error.as_ref()) {
            return format!("{} {}", crate::format::error_title(error), error.message);
        }
        match &self.version.value {
            Some(version) => t!("app.settings.git.note", version = version),
            None => t!("app.settings.git.reading"),
        }
    }

    pub fn person(&self, this: &Entity<Self>) -> Row {
        let values = self.values.value.clone().unwrap_or_default();
        let hint = match (values.name, values.email) {
            (None, None) => t!("app.settings.git.no_person"),
            (name, email) => format!("{} <{}>", name.unwrap_or_default(), email.unwrap_or_default()),
        };
        let owner = this.downgrade();
        let title = t!("app.settings.git.person");
        let control = small("setting-person", t!("app.settings.change"))
            .disabled(self.busy())
            .accessibility_label(title.clone())
            .on_click(move |_, window, cx| ask_person(&owner, window, cx));
        Row::new(title, hint, control)
    }

    pub fn default_branch(&self, this: &Entity<Self>) -> Row {
        let title = t!("app.settings.git.default_branch");
        let current = self
            .values
            .value
            .as_ref()
            .and_then(|values| values.default_branch.clone());
        let label = current.clone().unwrap_or_else(|| t!("desktop.settings.standard"));
        let owner = this.downgrade();
        let control = small("setting-default-branch", label)
            .dropdown_caret(true)
            .disabled(self.busy())
            .accessibility_label(title.clone())
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, _, _| {
                let entry = |label: String, name: Option<String>| {
                    let owner = owner.clone();
                    PopupMenuItem::new(label)
                        .checked(name == current)
                        .on_click(move |_, window, cx| choose_branch(&owner, name.clone(), window, cx))
                };
                let own = current.iter().map(String::as_str);
                let own = own.filter(|name| !BRANCHES.contains(name));
                let menu = BRANCHES.into_iter().chain(own).fold(
                    menu.item(entry(t!("desktop.settings.standard"), None)),
                    |menu, name| menu.item(entry(name.to_owned(), Some(name.to_owned()))),
                );
                let owner = owner.clone();
                menu.separator().item(
                    PopupMenuItem::new(t!("app.settings.other"))
                        .on_click(move |_, window, cx| ask_branch(owner.clone(), window, cx)),
                )
            });
        Row::new(title, t!("app.settings.git.default_branch_hint"), control)
    }

    pub fn signing(&self, this: &Entity<Self>) -> Row {
        let title = t!("app.settings.git.sign");
        let owner = this.downgrade();
        let on = self
            .values
            .value
            .as_ref()
            .is_some_and(|values| values.sign_commits);
        let control = Switch::new("setting-sign")
            .checked(on)
            .disabled(self.busy())
            .accessibility_label(title.clone())
            .on_click(move |on: &bool, window, cx| {
                let (on, handle) = (*on, window.window_handle());
                let _ = owner.update(cx, |this, cx| {
                    this.write(handle, cx, move |config| config.set_sign_commits(on), |_| {});
                });
            });
        Row::new(title, t!("app.settings.git.sign_hint"), control)
    }
}

fn choose_branch(owner: &WeakEntity<GitSettings>, name: Option<String>, window: &Window, cx: &mut App) {
    let handle = window.window_handle();
    let _ = owner.update(cx, |this, cx| {
        this.write(
            handle,
            cx,
            move |config| config.set_default_branch(name.as_deref()),
            |_| {},
        );
    });
}

fn ask_branch(owner: WeakEntity<GitSettings>, window: &mut Window, cx: &mut App) {
    let spec = Prompt {
        title: t!("app.settings.git.default_branch"),
        note: None,
        fields: vec![Field::new(t!("desktop.command.name")).placeholder("main")],
        toggles: Vec::new(),
        submit: t!("app.common.save"),
    };
    prompt(spec, window, cx, move |answers, window, cx| {
        choose_branch(&owner, Some(answers.text(0).trim().to_owned()), window, cx);
    });
}

fn ask_person(owner: &WeakEntity<GitSettings>, window: &mut Window, cx: &mut App) {
    let owner = owner.clone();
    let values = owner.read_with(cx, |this, _| this.values.value.clone());
    let values = values.ok().flatten().unwrap_or_default();
    let spec = Prompt {
        title: t!("app.settings.git.person"),
        note: Some(t!("app.settings.git.person_note")),
        fields: vec![
            Field::new(t!("app.identity.name")).value(values.name.unwrap_or_default()),
            Field::new(t!("app.identity.email"))
                .value(values.email.unwrap_or_default())
                .placeholder("name@example.com"),
        ],
        toggles: Vec::new(),
        submit: t!("app.common.save"),
    };
    prompt(spec, window, cx, move |answers, window, cx| {
        let person = KnownIdentity {
            name: answers.text(0).trim().to_owned(),
            email: answers.text(1).trim().to_owned(),
        };
        let (known, handle) = (person.clone(), window.window_handle());
        let _ = owner.update(cx, |this, cx| {
            this.write(
                handle,
                cx,
                move |config| config.set_person(&person.name, &person.email),
                // Forms for commits look at this to find out that the author may be another one
                move |cx| update_settings(cx, |settings| settings.remember_identity(known)),
            );
        });
    });
}
