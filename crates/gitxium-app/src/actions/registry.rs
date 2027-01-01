//! Every command of the client, once. Menus, the palette, buttons and keys take the name, the condition, the reason
//! and the execution from here, so that all of them agree.

use std::path::PathBuf;

use gitxium_core::{
    commit::ResetMode,
    link::Link,
    merge::Choice,
    model::{DiffSource, FileChange, RefInfo, RefKind},
    patch::PatchSource,
    remote::PullMode,
    sequence::ReplayAction,
    tools::ToolKind,
};
use gitxium_i18n::{Language, t, translate, translate_in};
use gpui_kit::{Action, App, Context, Entity, Window};

use super::{
    scene::{Head, Need, Scene, missing},
    schemes::Keys,
    target::{FileSource, Files, Kind, Object},
    *,
};
use crate::{
    closing,
    commands::{self, Version, WorktreeFrom, copy},
    format::shortened,
    hosting,
    icons::IconName,
    settings::{RecentRepo, Settings, update_settings},
    shell::Shell,
    state::{RepoState, Running},
    terminal::layout::{Axis, Toward},
    views::{
        about, annotations, browse,
        connections::{self, Section},
        crash_reports, custom_actions, diagnostics, explain, guide,
        history::{columns::next_detail_place, scope::toggle_current},
        hosting::Kind as HostingKind,
        release_notes,
        rescue::Section as RescueSection,
        rework::Wish,
        settings_dialog, shortcuts,
        sidebar::Page,
        simple::Include,
        trouble, updates,
        workspace::Workspace,
    },
    windows::{self, Destination},
};

/// Where a command makes sense. Keys only conflict within overlapping scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Always.
    App,
    /// With an open repository.
    Repository,
    /// While a list has the keyboard.
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    /// Changes nothing in the repository, so an outdated target does no harm.
    Read,
    /// Changes the repository and can be undone.
    Write,
    /// Cannot simply be undone: only ever opens a confirmation or a preview.
    Danger,
}

/// How a command is carried out.
#[derive(Clone, Copy)]
pub enum Run {
    App(fn(&mut Shell, &mut Window, &mut Context<Shell>)),
    Workspace(fn(&mut Workspace, &mut Window, &mut Context<Workspace>)),
    Repo(fn(&Entity<RepoState>, &mut Window, &mut App)),
    Commit(fn(&Entity<RepoState>, String, &mut Window, &mut App)),
    Ref(fn(&Entity<RepoState>, &RefInfo, &mut Window, &mut App)),
    Object(fn(&Entity<RepoState>, &Object, &mut Window, &mut App)),
    /// For objects that open a page of their repository.
    Page(fn(&mut Workspace, &Object, &mut Window, &mut Context<Workspace>)),
    /// For objects that open or close tabs.
    Tabs(fn(&mut Shell, &Object, &mut Window, &mut Context<Shell>)),
    /// The focused list handles the action itself.
    List,
}

#[derive(Clone, Copy)]
pub struct Command {
    /// Stable: settings store it.
    pub id: &'static str,
    /// Translation key of the name without an object.
    label: &'static str,
    /// Translation key of the name with an object; may use `{name}`, `{count}`, `{branch}`, `{base}` and `{editor}`.
    named: Option<&'static str>,
    /// Translation key of the name for several commits or repositories at once; may use `{count}`. Without it the
    /// command takes only one.
    many: Option<&'static str>,
    /// The names above say where the current branch is, so `{key}_detached` is used when there is none.
    names_head: bool,
    pub icon: IconName,
    /// English Git words, so commands are found whatever the interface language is.
    pub words: &'static str,
    pub scope: Scope,
    pub wants: Option<Kind>,
    pub needs: &'static [Need],
    pub risk: Risk,
    /// Simple mode only tells that professional mode has it.
    pub advanced: bool,
    /// Simple mode does not even mention it.
    pub hidden_in_simple: bool,
    /// Offered only where its object is shown; for the project in front it would be pointless.
    pub menu_only: bool,
    /// For switches: whether it is on.
    checked: Option<fn(&Settings) -> bool>,
    /// Its keys do nothing while text is typed, where they have a meaning of their own.
    pub not_in_text: bool,
    /// Its keys only count in lists, where a focused control still comes first. Menus reach it from anywhere.
    keys_in_lists: bool,
    /// Can be asked for while the repository is being changed: it does not touch what that is about, or waits in line.
    pub meanwhile: bool,
    /// The base that a shortcut scheme overrides.
    pub(super) keys: Keys,
    action: Option<fn() -> Box<dyn Action>>,
    run: Run,
}

const fn command(
    id: &'static str,
    label: &'static str,
    icon: IconName,
    words: &'static str,
    run: Run,
) -> Command {
    let (scope, wants) = match run {
        Run::App(_) => (Scope::App, None),
        Run::Workspace(_) | Run::Repo(_) => (Scope::Repository, None),
        Run::Commit(_) => (Scope::Repository, Some(Kind::Commit)),
        Run::Ref(_) => (Scope::Repository, Some(Kind::Ref)),
        Run::Object(_) | Run::Page(_) => (Scope::Repository, None),
        Run::Tabs(_) => (Scope::App, Some(Kind::Project)),
        Run::List => (Scope::List, None),
    };
    Command {
        id,
        label,
        named: None,
        many: None,
        names_head: false,
        icon,
        words,
        scope,
        wants,
        needs: &[],
        risk: Risk::Write,
        advanced: false,
        hidden_in_simple: false,
        menu_only: false,
        checked: None,
        not_in_text: false,
        keys_in_lists: false,
        meanwhile: false,
        keys: Keys::NONE,
        action: None,
        run,
    }
}

impl Command {
    const fn named(mut self, key: &'static str) -> Self {
        self.named = Some(key);
        self
    }

    const fn many(mut self, key: &'static str) -> Self {
        self.many = Some(key);
        self
    }

    const fn names_head(mut self) -> Self {
        self.names_head = true;
        self
    }

    const fn needs(mut self, needs: &'static [Need]) -> Self {
        self.needs = needs;
        self
    }

    const fn wants(mut self, kind: Kind) -> Self {
        self.wants = Some(kind);
        self
    }

    const fn within(mut self, scope: Scope) -> Self {
        self.scope = scope;
        self
    }

    const fn keys(mut self, keys: &'static [&'static str]) -> Self {
        self.keys = Keys::same(keys);
        self
    }

    const fn keys_by_system(mut self, mac: &'static [&'static str], other: &'static [&'static str]) -> Self {
        self.keys = Keys::by_system(mac, other);
        self
    }

    const fn on(mut self, action: fn() -> Box<dyn Action>) -> Self {
        self.action = Some(action);
        self
    }

    const fn reads(mut self) -> Self {
        self.risk = Risk::Read;
        self
    }

    const fn danger(mut self) -> Self {
        self.risk = Risk::Danger;
        self
    }

    const fn meanwhile(mut self) -> Self {
        self.meanwhile = true;
        self
    }

    const fn advanced(mut self) -> Self {
        self.advanced = true;
        self
    }

    const fn professional(mut self) -> Self {
        self.hidden_in_simple = true;
        self.advanced()
    }

    pub fn is_hidden(&self, settings: &Settings) -> bool {
        self.hidden_in_simple && settings.simple
    }

    const fn menu_only(mut self) -> Self {
        self.menu_only = true;
        self
    }

    const fn not_in_text(mut self) -> Self {
        self.not_in_text = true;
        self
    }

    const fn checked(mut self, checked: fn(&Settings) -> bool) -> Self {
        self.checked = Some(checked);
        self
    }

    pub fn is_checked(&self, settings: &Settings) -> bool {
        self.checked.is_some_and(|checked| checked(settings))
    }

    /// Whether it can act on several objects at once.
    pub fn takes_several(&self) -> bool {
        self.many.is_some()
    }

    /// What keys and the system menu dispatch.
    pub fn action(&'static self) -> Box<dyn Action> {
        match self.action {
            Some(action) => action(),
            None => Box::new(Invoke(self)),
        }
    }

    pub fn has_own_action(&self) -> bool {
        self.action.is_some()
    }

    const fn keys_in_lists(mut self) -> Self {
        self.keys_in_lists = true;
        self
    }

    pub fn has_list_keys(&self) -> bool {
        self.keys_in_lists || self.scope == Scope::List
    }

    #[cfg(test)]
    pub fn is_handled_by_lists(&self) -> bool {
        matches!(self.run, Run::List)
    }

    pub fn label(&self) -> String {
        translate(self.label, &[])
    }

    /// The name with its object, such as "Fetch origin".
    pub fn label_for(&self, object: Option<&Object>, scene: &Scene) -> String {
        if let Some(object) = object.filter(|_| *self == FAVORITE_PROJECT) {
            return if scene.settings.desktop.library.are_favorites(object.projects()) {
                t!("desktop.home.unfavorite")
            } else {
                t!("desktop.home.add_favorite")
            };
        }
        if self.opens_page()
            && let Some(site) = scene.site(object)
        {
            return hosting::open_on(&site.host);
        }
        let several = object
            .is_some_and(|object| object.is_several() || object.kind() == Kind::Files && object.count() > 1);
        let key = match (self.many.filter(|_| several), object) {
            (Some(many), _) => Some(many),
            (None, None) => None,
            // Several have no name in common
            (None, Some(Object::Refs(refs))) if refs.len() != 1 => None,
            (None, Some(_)) => self.named,
        };
        let Some((key, object)) = key.zip(object) else {
            return match object {
                Some(Object::Project(path)) if self.id == PIN_TAB.id && scene.is_pinned(path) => {
                    t!("app.command.unpin_tab")
                }
                _ if self.id == UNDO.id => scene.undo_label().unwrap_or_else(|| self.label()),
                _ => self.label(),
            };
        };
        let base = scene.compare_base().map(|base| shortened(&base.label));
        // Without these the name would leave a gap in the text
        if key == "app.compare.with_base" && base.is_none()
            || key == EDIT_IN && scene.editor.is_none()
            || self.names_head && scene.head().is_none()
        {
            return self.label();
        }
        let (key, branch) = match scene.head() {
            Some(Head::Branch(name)) => (key.to_owned(), shortened(&name)),
            Some(Head::Detached) if self.names_head => (format!("{key}_detached"), String::new()),
            _ => (key.to_owned(), String::new()),
        };
        translate(
            &key,
            &[
                ("name", &shortened(&object.name())),
                ("count", &object.count().to_string()),
                ("branch", &branch),
                ("base", &base.unwrap_or_default()),
                ("editor", scene.editor.as_deref().unwrap_or_default()),
            ],
        )
    }

    /// Whether it opens a web page, whose host its name tells.
    pub fn opens_page(&self) -> bool {
        [&WEB_PROJECT, &WEB_COMMIT, &WEB_REF, &WEB_REMOTE, &WEB_FILE].contains(&self)
    }

    /// The icon in menus. Only the usual commands have one there: a column full of them helps nobody to find anything.
    pub fn menu_icon(&self) -> Option<IconName> {
        PICTURED.contains(&self).then_some(self.icon)
    }

    /// Whether the palette can ask for the object when nothing is selected.
    pub fn can_ask(&self) -> bool {
        self.wants.is_some_and(Kind::can_be_picked)
    }

    /// Like `check`, for entries that ask for a missing object when they are chosen.
    pub fn check_offer(&self, scene: &Scene, object: Option<&Object>) -> Result<(), String> {
        if object.is_none() && self.can_ask() {
            self.check_situation(scene)?;
            return self.needs.iter().try_for_each(|need| scene.check(*need, None));
        }
        self.check(scene, object)
    }

    /// The operation this command has to wait for.
    pub(super) fn waits_for<'a>(&self, scene: &Scene<'a>) -> Option<&'a Running> {
        let changes = self.scope == Scope::Repository && self.risk != Risk::Read && !self.meanwhile;
        scene.repo.filter(|_| changes)?.changing()
    }

    fn check_situation(&self, scene: &Scene) -> Result<(), String> {
        if self.scope != Scope::App && scene.repo.is_none() {
            return Err(t!("app.reason.no_repository"));
        }
        if self.advanced && scene.settings.simple {
            return Err(t!("app.reason.professional_only"));
        }
        // Buttons and menus would flicker with every quick operation; `perform` looks at those as well
        if self.waits_for(scene).is_some_and(|running| running.shown) {
            // Short, because a menu repeats it in many entries. The status bar names the operation
            return Err(t!("app.reason.unfinished"));
        }
        Ok(())
    }

    /// Everyday words for what the command achieves, one text per language with entries split by "/".
    fn alias_key(&self) -> String {
        format!("app.alias.{}", self.id.replace('.', "_"))
    }

    /// Text the palette searches: names and aliases of the current language and of English, plus Git's words.
    pub fn search_text(&self) -> String {
        let current = gitxium_i18n::current_language();
        let mut parts = vec![self.words.to_owned()];
        for language in [current, Language::En] {
            parts.push(translate_in(language, self.label, &[]));
            parts.push(translate_in(language, &self.alias_key(), &[]));
        }
        parts.join(" ").to_lowercase()
    }

    #[cfg(test)]
    pub fn translation_keys(&self) -> Vec<String> {
        let mut keys = vec![self.label.to_owned()];
        for key in [self.named, self.many].into_iter().flatten() {
            keys.push(key.to_owned());
            if self.names_head {
                keys.push(format!("{key}_detached"));
            }
        }
        if !self.is_handled_by_lists() {
            keys.push(self.alias_key());
        }
        keys
    }

    /// Whether the command can run now, or why not.
    pub fn check(&self, scene: &Scene, object: Option<&Object>) -> Result<(), String> {
        self.check_situation(scene)?;
        if let Some(kind) = self.wants
            && object.is_none_or(|object| object.kind() != kind)
        {
            return Err(missing(kind));
        }
        if let Some(object) = object.filter(|object| object.is_several())
            && self.many.is_none()
        {
            return Err(match object.kind() {
                Kind::Project => t!("desktop.reason.one_repository"),
                Kind::Stash => t!("repo.reason.one_stash"),
                _ => t!("app.reason.one_commit"),
            });
        }
        if let (Some(object), Some(repo)) = (object, scene.repo)
            && self.risk != Risk::Read
            && !object.is_current(repo)
        {
            return Err(t!("app.reason.changed"));
        }
        self.needs.iter().try_for_each(|need| scene.check(*need, object))
    }

    /// Whether this leads to a page or changes the window of the repository, instead of only asking and working.
    pub(super) fn needs_home(&self) -> bool {
        match self.run {
            Run::App(_) | Run::Workspace(_) | Run::Page(_) | Run::Tabs(_) | Run::List => true,
            Run::Repo(_) | Run::Commit(_) | Run::Ref(_) => false,
            Run::Object(_) => self.id.starts_with("compare.") || *self == LINE_HISTORY,
        }
    }

    pub(super) fn run(&self, call: Call, window: &mut Window, cx: &mut App) {
        let Call {
            shell,
            workspace,
            object,
        } = call;
        let repo = workspace
            .as_ref()
            .map(|workspace| workspace.read(cx).state.clone());
        match (self.run, repo, object) {
            (Run::App(run), ..) => shell.update(cx, |shell, cx| run(shell, window, cx)),
            (Run::Tabs(run), _, Some(object)) => {
                shell.update(cx, |shell, cx| run(shell, &object, window, cx));
            }
            (Run::Page(run), _, Some(object)) => {
                if let Some(workspace) = workspace {
                    workspace.update(cx, |workspace, cx| run(workspace, &object, window, cx));
                }
            }
            (Run::Workspace(run), ..) => {
                if let Some(workspace) = workspace {
                    workspace.update(cx, |workspace, cx| run(workspace, window, cx));
                }
            }
            (Run::Repo(run), Some(repo), _) => run(&repo, window, cx),
            (Run::Commit(run), Some(repo), Some(Object::Commit(id))) => run(&repo, id, window, cx),
            (Run::Ref(run), Some(repo), Some(Object::Ref { info, .. })) => run(&repo, &info, window, cx),
            (Run::Object(run), Some(repo), Some(object)) => run(&repo, &object, window, cx),
            // `check` has already refused a missing object or repository
            _ => {}
        }
    }
}

impl PartialEq for Command {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id)
    }
}

/// A command about to run: resolved and checked.
pub(super) struct Call {
    pub shell: Entity<Shell>,
    pub workspace: Option<Entity<Workspace>>,
    pub object: Option<Object>,
}

macro_rules! commands {
    ($($name:ident = $command:expr;)*) => {
        $(pub static $name: Command = $command;)*
        /// In the order the palette lists them.
        pub static ALL: &[&Command] = &[$(&$name),*];
    };
}

commands! {
    // ---- Repository ----
    SYNC = command("repository.sync", "app.command.sync", IconName::ArrowDownUp, "sync push pull",
        Run::Repo(commands::sync))
        .on(|| Box::new(Sync)).needs(&[Need::Idle, Need::NoConflicts]);
    COMMIT = command("repository.commit", "app.command.commit", IconName::Check, "commit save",
        Run::Workspace(Workspace::commit))
        .on(|| Box::new(Commit)).keys(&["secondary-enter"]).meanwhile();
    COMMIT_PUSH = command("repository.commit_push", "commit.and_push", IconName::ArrowUpToLine, "commit push upload",
        Run::Workspace(Workspace::commit_and_push))
        .keys(&["secondary-shift-enter"]).needs(&[Need::OnBranch]).meanwhile();
    UNDO = command("repository.undo", "app.command.undo", IconName::Undo2, "undo",
        Run::Repo(commands::undo))
        .on(|| Box::new(UndoOperation)).keys(&["secondary-z"]).not_in_text().needs(&[Need::CanUndo]);
    IDENTITY = command("repository.identity", "app.command.identity", IconName::User, "author user.name user.email config",
        Run::Repo(|repo, window, cx| commands::ask_identity(repo, |_, _| {}, window, cx))).meanwhile();
    IGNORED = command("view.ignored", "app.command.ignored", IconName::EyeOff, "ignored gitignore",
        Run::Repo(commands::show_ignored)).reads();
    REDO = command("repository.redo", "app.command.redo", IconName::Redo2, "redo",
        Run::Repo(|repo, _, cx| commands::redo(repo, cx)))
        .on(|| Box::new(RedoOperation)).keys(&["secondary-shift-z"]).not_in_text().needs(&[Need::CanRedo]);
    SHOW_CHANGES = command("view.changes", "app.nav.changes", IconName::FileDiff, "changes status",
        Run::Workspace(|view, window, cx| view.show(Page::Changes, window, cx)))
        .on(|| Box::new(ShowChanges)).keys(&["secondary-1"]).reads();
    SHOW_HISTORY = command("view.history", "app.nav.history", IconName::GitCommitHorizontal, "history log",
        Run::Workspace(|view, window, cx| view.show(Page::History, window, cx)))
        .on(|| Box::new(ShowHistory)).keys(&["secondary-2"]).reads();
    SHOW_JOURNAL = command("view.journal", "app.nav.journal", IconName::Clock, "journal operations",
        Run::Workspace(|view, window, cx| view.show(Page::Journal, window, cx)))
        .on(|| Box::new(ShowJournal)).keys(&["secondary-3"]).reads();
    HANDOVER = command("view.handover", "app.command.handover", IconName::Bot, "agent task handover review",
        Run::Workspace(Workspace::show_tasks)).reads();
    NEW_TASK = command("task.create", "app.command.new_task", IconName::FolderPlus, "agent task worktree new",
        Run::Repo(commands::new_task))
        .needs(&[Need::Commits]);
    PULLS = command("view.pulls", "hosting.command.pulls", IconName::GitMerge, "pull merge request pr mr review",
        Run::Workspace(|view, window, cx| view.show_hosting(HostingKind::Pulls, window, cx))).reads();
    ISSUES = command("view.issues", "hosting.command.issues", IconName::CircleAlert, "issues bugs tickets",
        Run::Workspace(|view, window, cx| view.show_hosting(HostingKind::Issues, window, cx))).reads();
    ANNOTATIONS = command("view.annotations", "hosting.command.annotations", IconName::Pencil,
        "remarks comments annotate review agent",
        Run::Repo(annotations::open)).reads();
    EXPLAIN_CHANGES = command("ai.explain_changes", "hosting.command.explain_changes", IconName::Sparkles,
        "explain ai changes",
        Run::Repo(|repo, window, cx| explain::changes(repo, DiffSource::Worktree, Vec::new(), window, cx)))
        .needs(&[Need::Changes]).reads();
    WEB_PROJECT = command("web.project", "hosting.command.web_project", IconName::Globe,
        "browse web page github gitlab gitee",
        Run::Repo(|repo, _, cx| hosting::open_page_of(repo, None, cx)))
        .needs(&[Need::Site]).reads();
    RESCUE = command("view.rescue", "app.command.rescue", IconName::ArchiveRestore, "rescue recover lost reflog",
        Run::Workspace(|view, window, cx| view.show_rescue(RescueSection::Commits, window, cx)))
        .on(|| Box::new(ShowRescue)).reads();
    TROUBLE = command("app.trouble", "trouble.command", IconName::ShieldAlert,
        "help trouble problem wrong mistake fix how do i",
        Run::Repo(trouble::open)).reads();
    BISECT = command("view.bisect", "app.command.bisect", IconName::Search, "bisect find bad commit",
        Run::Workspace(|view, window, cx| view.show_rescue(RescueSection::Bisect, window, cx)))
        .on(|| Box::new(ShowBisect)).reads().professional();
    WORKTREES = command("view.worktrees", "app.command.worktrees", IconName::FolderTree, "worktrees overview",
        Run::Workspace(|view, window, cx| view.show_rescue(RescueSection::Worktrees, window, cx)))
        .on(|| Box::new(ShowWorktrees)).reads().professional();
    STORAGE = command("view.storage", "app.command.storage", IconName::Archive, "snapshot storage clean",
        Run::Workspace(|view, window, cx| view.show_rescue(RescueSection::Storage, window, cx)))
        .on(|| Box::new(ShowStorage)).reads().professional();
    SEARCH = command("view.search", "app.command.search", IconName::Search, "search find",
        Run::Workspace(Workspace::search))
        .on(|| Box::new(Search)).keys(&["secondary-f"]).reads();
    SHOW_HEAD = command("view.head", "app.command.show_head", IconName::GitCommitHorizontal, "go to head current",
        Run::Workspace(Workspace::reveal_head))
        .needs(&[Need::Commits]).reads().advanced();
    TOGGLE_SIDEBAR = command("view.sidebar", "history_bar.sidebar.command", IconName::PanelLeft,
        "toggle hide show collapse sidebar side panel",
        Run::Workspace(Workspace::toggle_sidebar))
        .keys_by_system(&["ctrl-cmd-s"], &["f9"]).checked(|settings| !settings.sidebar_hidden).reads().professional();
    LOCATE_BRANCH = command("view.locate_branch", "repo.sidebar.locate", IconName::LocateFixed,
        "locate reveal find current branch head sidebar",
        Run::Workspace(Workspace::locate_branch))
        .keys(&["secondary-shift-g"]).needs(&[Need::Commits, Need::OnBranch]).reads().professional();
    FOLD_BRANCHES = command("view.fold_branches", "repo.sidebar.fold", IconName::FoldVertical,
        "fold collapse all folders branches sidebar",
        Run::Workspace(|view, _, cx| view.fold_branches(true, cx)))
        .reads().professional();
    UNFOLD_BRANCHES = command("view.unfold_branches", "repo.sidebar.unfold", IconName::UnfoldVertical,
        "unfold expand all folders branches sidebar",
        Run::Workspace(|view, _, cx| view.fold_branches(false, cx)))
        .reads().professional();
    SHOW_COMMIT = command("commit.show", "app.command.show_commit", IconName::GitCommitHorizontal, "go to commit",
        Run::Page(|view, object, window, cx| {
            if let Object::Commit(id) = object {
                view.reveal(id, window, cx);
            }
        }))
        .wants(Kind::Commit).reads().advanced();
    SHOW_REF = command("branch.show", "app.command.show_ref", IconName::GitBranch, "go to branch tag",
        Run::Page(|view, object, window, cx| {
            if let Object::Ref { info, .. } = object {
                view.reveal(&info.target, window, cx);
            }
        }))
        .wants(Kind::Ref).named("app.branch.locate").reads().advanced();
    PREVIEW = command("view.preview", "app.command.preview", IconName::Eye, "quick preview look",
        Run::Workspace(Workspace::toggle_preview))
        .on(|| Box::new(QuickPreview)).keys_in_lists().not_in_text().reads();
    GO_BACK = command("view.back", "app.nav.back", IconName::ArrowLeft, "back previous",
        Run::Workspace(|view, window, cx| view.step(true, window, cx)))
        .on(|| Box::new(NavigateBack)).keys_by_system(&["cmd-["], &["alt-left"]).reads().advanced();
    GO_FORWARD = command("view.forward", "app.nav.forward", IconName::ArrowRight, "forward next",
        Run::Workspace(|view, window, cx| view.step(false, window, cx)))
        .on(|| Box::new(NavigateForward)).keys_by_system(&["cmd-]"], &["alt-right"]).reads().advanced();
    BROWSE_COMMIT = command("commit.browse", "app.browse.commit", IconName::FolderTree, "browse files tree ls-tree",
        Run::Object(browse::open_object))
        .wants(Kind::Commit).named("app.browse.files").reads().advanced();
    BROWSE_REF = command("branch.browse", "app.browse.ref", IconName::FolderTree, "browse files tree branch tag",
        Run::Object(browse::open_object))
        .wants(Kind::Ref).named("app.browse.files").reads().advanced();
    NEXT_CHANGE = command("diff.next_change", "diff.command.next", IconName::ArrowDown, "next change hunk diff",
        Run::Workspace(|view, window, cx| view.step_change(true, window, cx)))
        .on(|| Box::new(NextChange)).keys(&["f7"]).reads();
    PREVIOUS_CHANGE = command("diff.previous_change", "diff.command.previous", IconName::ArrowUp,
        "previous change hunk diff",
        Run::Workspace(|view, window, cx| view.step_change(false, window, cx)))
        .on(|| Box::new(PreviousChange)).keys(&["shift-f7"]).reads();
    // Where arrow keys with these modifiers mean nothing in a text
    TAKE_LEFT = command("merge.take_left", "merging.command.take_left", IconName::ArrowLeft,
        "merge resolve conflict ours left accept",
        Run::Workspace(|view, window, cx| view.decide_conflict(Choice::Left, window, cx)))
        .on(|| Box::new(TakeLeft)).keys_by_system(&["ctrl-cmd-left"], &["alt-shift-left"]).reads();
    TAKE_RIGHT = command("merge.take_right", "merging.command.take_right", IconName::ArrowRight,
        "merge resolve conflict theirs right accept",
        Run::Workspace(|view, window, cx| view.decide_conflict(Choice::Right, window, cx)))
        .on(|| Box::new(TakeRight)).keys_by_system(&["ctrl-cmd-right"], &["alt-shift-right"]).reads();
    TAKE_BOTH = command("merge.take_both", "merging.command.take_both", IconName::ArrowDownUp,
        "merge resolve conflict both union accept",
        Run::Workspace(|view, window, cx| view.decide_conflict(Choice::Both, window, cx)))
        .on(|| Box::new(TakeBoth)).keys_by_system(&["ctrl-cmd-b"], &["alt-shift-down"]).reads();
    TAKE_NEITHER = command("merge.take_neither", "merging.command.take_neither", IconName::Close,
        "merge resolve conflict base neither ancestor",
        Run::Workspace(|view, window, cx| view.decide_conflict(Choice::Neither, window, cx)))
        .on(|| Box::new(TakeNeither)).reads();
    FULL_DIFF = command("diff.full", "diff.command.full", IconName::Maximize2, "full screen diff maximize zoom",
        Run::Workspace(Workspace::toggle_full_diff))
        .on(|| Box::new(FullDiff)).keys(&["shift-f11"]).reads();
    EDIT_FILE = command("diff.edit", "diff.command.edit", IconName::Pencil, "edit file in place diff",
        Run::Workspace(Workspace::edit_shown_file)).meanwhile();
    SAVE_FILE = command("diff.save", "diff.command.save", IconName::Save, "save edited file",
        Run::Workspace(Workspace::save_shown_file))
        .on(|| Box::new(SaveFile)).keys(&["secondary-s"]).meanwhile();
    FILTER = command("view.filter", "app.filter.title", IconName::Funnel, "filter log author date path",
        Run::Workspace(Workspace::filter))
        .reads().advanced();
    COPY_SEARCH = command("view.copy_search", "app.command.copy_search", IconName::Copy, "copy git log command search",
        Run::Workspace(Workspace::copy_search))
        .reads().advanced();
    CURRENT_BRANCH = command("view.current_branch", "app.command.current_branch", IconName::GitBranch,
        "all branches current branch only log",
        Run::Repo(|repo, _, cx| toggle_current(repo, cx)))
        .reads().advanced();
    DETAIL_PLACE = command("view.detail_place", "app.command.detail_place", IconName::Rows2, "details panel below right hide",
        Run::App(|_, _, cx| next_detail_place(cx)))
        .reads().advanced();
    REFLOG = command("view.reflog", "app.command.reflog", IconName::Clock, "reflog head history",
        Run::Workspace(|view, window, cx| view.show_reflog("HEAD".into(), window, cx)))
        .reads().advanced();
    REFLOG_OF = command("branch.reflog", "app.command.reflog_of", IconName::Clock, "reflog branch",
        Run::Ref(|repo, info, _, cx| commands::show_reflog(repo, info.full_name.clone(), cx)))
        .needs(&[Need::Branch]).reads().advanced();
    TOGGLE_TERMINAL = command("view.terminal", "desktop.terminal.toggle", IconName::SquareTerminal,
        "terminal shell console",
        Run::Workspace(Workspace::toggle_terminal))
        .on(|| Box::new(ToggleTerminal)).keys(&["ctrl-`"]).reads();
    NEW_TERMINAL = command("terminal.new", "desktop.terminal.new", IconName::SquareTerminal,
        "terminal new shell tab",
        Run::Workspace(Workspace::new_terminal))
        .on(|| Box::new(NewTerminal)).keys(&["ctrl-~"]).reads();
    FILL_TERMINAL = command("terminal.fill", "desktop.terminal.fill", IconName::Maximize2,
        "terminal full tab switch repository",
        Run::Workspace(Workspace::toggle_full_terminal))
        .on(|| Box::new(FillTerminal)).keys(&["secondary-5"]).reads();
    SPLIT_TERMINAL_RIGHT = command("terminal.split_right", "desktop.terminal.split_right", IconName::Columns2,
        "terminal split pane right vertical",
        Run::Workspace(|view, window, cx| view.split_terminal(Axis::Row, window, cx)))
        .on(|| Box::new(SplitTerminalRight)).keys_by_system(&["cmd-\\"], &["ctrl-shift-d"]).reads();
    SPLIT_TERMINAL_DOWN = command("terminal.split_down", "desktop.terminal.split_down", IconName::Rows2,
        "terminal split pane down horizontal",
        Run::Workspace(|view, window, cx| view.split_terminal(Axis::Column, window, cx)))
        .on(|| Box::new(SplitTerminalDown)).keys_by_system(&["cmd-|"], &["ctrl-shift-j"]).reads();
    FOCUS_TERMINAL_LEFT = command("terminal.focus_left", "desktop.terminal.focus_left", IconName::ArrowLeft,
        "terminal pane focus left",
        Run::Workspace(|view, window, cx| view.focus_terminal(Toward::Left, window, cx)))
        .on(|| Box::new(FocusTerminalLeft)).keys_by_system(&["cmd-alt-left"], &["ctrl-shift-left"]).reads();
    FOCUS_TERMINAL_RIGHT = command("terminal.focus_right", "desktop.terminal.focus_right", IconName::ArrowRight,
        "terminal pane focus right",
        Run::Workspace(|view, window, cx| view.focus_terminal(Toward::Right, window, cx)))
        .on(|| Box::new(FocusTerminalRight)).keys_by_system(&["cmd-alt-right"], &["ctrl-shift-right"]).reads();
    FOCUS_TERMINAL_UP = command("terminal.focus_up", "desktop.terminal.focus_up", IconName::ArrowUp,
        "terminal pane focus up",
        Run::Workspace(|view, window, cx| view.focus_terminal(Toward::Up, window, cx)))
        .on(|| Box::new(FocusTerminalUp)).keys_by_system(&["cmd-alt-up"], &["ctrl-shift-up"]).reads();
    FOCUS_TERMINAL_DOWN = command("terminal.focus_down", "desktop.terminal.focus_down", IconName::ArrowDown,
        "terminal pane focus down",
        Run::Workspace(|view, window, cx| view.focus_terminal(Toward::Down, window, cx)))
        .on(|| Box::new(FocusTerminalDown)).keys_by_system(&["cmd-alt-down"], &["ctrl-shift-down"]).reads();
    NEXT_TERMINAL = command("terminal.next", "desktop.terminal.next", IconName::ArrowRight, "terminal next tab",
        Run::Workspace(|view, window, cx| view.step_terminal(true, window, cx)))
        .on(|| Box::new(NextTerminal)).keys(&["secondary-}"]).reads();
    PREVIOUS_TERMINAL = command("terminal.previous", "desktop.terminal.previous", IconName::ArrowLeft,
        "terminal previous tab",
        Run::Workspace(|view, window, cx| view.step_terminal(false, window, cx)))
        .on(|| Box::new(PreviousTerminal)).keys(&["secondary-{"]).reads();
    CLOSE_TERMINAL = command("terminal.close", "desktop.terminal.close_pane", IconName::Close,
        "terminal close pane kill shell",
        Run::Workspace(Workspace::close_terminal))
        .on(|| Box::new(CloseTerminal)).keys_by_system(&["cmd-alt-w"], &[]).reads();
    CLEAR_TERMINAL = command("terminal.clear", "desktop.terminal.clear_all", IconName::Trash,
        "terminal clear scrollback",
        Run::Workspace(Workspace::clear_terminal))
        .reads();
    ENLARGE_TERMINAL_TEXT = command("terminal.enlarge", "desktop.terminal.enlarge", IconName::Plus,
        "terminal font size bigger zoom in",
        Run::Workspace(|view, window, cx| view.scale_terminal(true, window, cx)))
        .on(|| Box::new(EnlargeTerminalText)).keys(&["secondary-=", "secondary-+"]).reads();
    REDUCE_TERMINAL_TEXT = command("terminal.reduce", "desktop.terminal.reduce", IconName::Minus,
        "terminal font size smaller zoom out",
        Run::Workspace(|view, window, cx| view.scale_terminal(false, window, cx)))
        .on(|| Box::new(ReduceTerminalText)).keys(&["secondary--"]).reads();
    BRANCH_TERMINAL = command("branch.terminal", "desktop.terminal.at_branch", IconName::SquareTerminal,
        "terminal branch worktree",
        Run::Page(Workspace::terminal_for))
        .wants(Kind::Ref).needs(&[Need::CheckedOut]).reads();
    COMMIT_TERMINAL = command("commit.terminal", "desktop.terminal.at_commit", IconName::SquareTerminal,
        "terminal commit worktree",
        Run::Page(Workspace::terminal_for))
        .wants(Kind::Commit).reads();
    WORKTREE_TERMINAL = command("worktree.terminal", "desktop.terminal.at_worktree", IconName::SquareTerminal,
        "terminal worktree",
        Run::Page(Workspace::terminal_for))
        .wants(Kind::Worktree).reads().professional();
    OPEN_EDITOR = command("repository.open_editor", "desktop.tools.open_editor", IconName::ExternalLink,
        "external editor ide code",
        Run::Repo(|repo, window, cx| commands::open_with(ToolKind::Editor, repo.read(cx).path(), window, cx)))
        .reads();
    REFRESH = command("repository.refresh", "app.command.refresh", IconName::RefreshCw, "refresh reload",
        Run::Repo(|repo, _, cx| repo.update(cx, |repo, cx| repo.refresh_everything(cx))))
        .on(|| Box::new(Refresh)).keys(&["secondary-r"]).reads();
    FETCH = command("repository.fetch", "app.command.fetch", IconName::CloudDownload, "fetch",
        Run::Repo(|repo, window, cx| commands::fetch(repo, None, window, cx)))
        .on(|| Box::new(Fetch)).needs(&[Need::Idle]);
    PULL = command("repository.pull", "app.command.pull", IconName::ArrowDownToLine, "pull merge",
        Run::Repo(|repo, _, cx| commands::pull(repo, PullMode::Merge, cx)))
        .on(|| Box::new(Pull)).needs(&[Need::Idle, Need::Settled, Need::OnBranch, Need::Upstream]);
    PULL_FAST_FORWARD = command("repository.pull_fast_forward", "app.pull.fast_forward",
        IconName::ArrowDownToLine, "pull ff-only",
        Run::Repo(|repo, _, cx| commands::pull(repo, PullMode::FastForward, cx)))
        .needs(&[Need::Idle, Need::Settled, Need::OnBranch, Need::Upstream]).advanced();
    PULL_REBASE = command("repository.pull_rebase", "app.pull.rebase", IconName::ArrowDownToLine, "pull rebase",
        Run::Repo(|repo, _, cx| commands::pull(repo, PullMode::Rebase, cx)))
        .needs(&[Need::Idle, Need::Settled, Need::OnBranch, Need::Upstream]).advanced();
    PUSH = command("repository.push", "app.command.push", IconName::ArrowUpToLine, "push publish",
        Run::Repo(commands::push))
        .on(|| Box::new(Push)).needs(&[Need::Idle, Need::Commits, Need::OnBranch]);
    PUSH_TAGS = command("repository.push_tags", "app.tag.push", IconName::Tag, "push tags",
        Run::Repo(commands::push_tags))
        .needs(&[Need::Idle, Need::Commits]).danger().advanced();
    FORCE_PUSH = command("repository.force_push", "app.force_push.menu", IconName::ArrowUpToLine,
        "force push with lease",
        Run::Repo(commands::force_push))
        .needs(&[Need::Idle, Need::Commits, Need::OnBranch]).danger().advanced();
    STASH = command("repository.stash", "app.command.stash", IconName::Archive, "stash shelve",
        Run::Repo(commands::stash))
        .on(|| Box::new(StashChanges)).needs(&[Need::NoConflicts, Need::Commits, Need::Changes]);
    IMPORT_PATCH = command("repository.import_patch", "app.command.import_patch", IconName::FileDiff, "apply patch am",
        Run::Repo(commands::import_patch))
        .needs(&[Need::NoConflicts]);
    EXPORT_STAGED = command("changes.export_staged", "app.command.export_staged", IconName::FileDiff, "export patch diff cached",
        Run::Repo(|repo, window, cx| {
            let source = PatchSource::Staged { paths: Vec::new() };
            commands::export_patch(repo, source, "staged", window, cx);
        }))
        .needs(&[Need::Staged]).reads().advanced();
    REVIEW_STAGED = command("changes.review_staged", "app.changes.review_staged", IconName::Eye,
        "review staged diff cached",
        Run::Repo(commands::review_staged))
        .needs(&[Need::Staged]).reads().advanced();
    REVIEW_REST = command("changes.review_rest", "app.changes.review_rest", IconName::Eye,
        "review unstaged diff",
        Run::Repo(commands::review_rest))
        .needs(&[Need::Unstaged]).reads().advanced();
    STAGE_ALL = command("changes.stage_all", "app.changes.stage_all", IconName::Plus, "stage add index",
        Run::Repo(|repo, _, cx| commands::stage(repo, Vec::new(), cx)))
        .needs(&[Need::Unstaged]).advanced().meanwhile();
    UNSTAGE_ALL = command("changes.unstage_all", "app.changes.unstage_all", IconName::Minus, "unstage index",
        Run::Repo(|repo, _, cx| commands::unstage(repo, Vec::new(), cx)))
        .needs(&[Need::Staged]).advanced().meanwhile();
    CONTINUE = command("ongoing.continue", "app.command.continue", IconName::Check,
        "continue merge rebase cherry-pick revert",
        Run::Repo(commands::continue_ongoing))
        .needs(&[Need::CanContinue]);
    SKIP = command("ongoing.skip", "app.command.skip", IconName::ArrowDown, "skip rebase cherry-pick",
        Run::Repo(commands::skip_ongoing))
        .needs(&[Need::CanSkip]).advanced();
    ABORT = command("ongoing.abort", "app.command.abort", IconName::Close, "abort merge rebase cherry-pick revert",
        Run::Repo(|repo, _, cx| commands::abort_ongoing(repo, cx)))
        .needs(&[Need::CanAbort]);
    REOPEN_CONFLICT = command("conflict.reopen", "merge.reopen", IconName::Undo2, "conflict reopen unresolve merge",
        Run::Repo(commands::reopen_conflict))
        .needs(&[Need::CanAbort]);
    // ---- Traps of merging ----
    REMEMBER_CONFLICTS = command("conflict.remember", "merge_traps.command.remember", IconName::Save,
        "rerere conflict remember resolution",
        Run::Repo(commands::toggle_memory));
    TAKEN_BACK = command("branch.taken_back", "merge_traps.command.taken_back", IconName::Undo2,
        "reverted merge missing revert reapply",
        Run::Ref(commands::find_taken_back))
        .named("merge_traps.command.taken_back_named").needs(&[Need::NotHead, Need::Settled, Need::Commits]).reads();
    MISSING_COMMITS = command("branch.missing", "merge_traps.command.missing", IconName::GitCommitHorizontal,
        "cherry missing commits hotfix backport cherry-pick",
        Run::Ref(commands::missing_commits))
        .named("merge_traps.command.missing_named").needs(&[Need::NotHead, Need::Commits]).reads();
    CREATE_BRANCH = command("branch.create", "app.command.branch", IconName::GitBranch, "branch create",
        Run::Repo(|repo, window, cx| commands::create_branch(repo, None, window, cx)))
        .on(|| Box::new(CreateBranch));
    CREATE_TAG = command("tag.create", "app.command.tag", IconName::Tag, "tag create",
        Run::Repo(|repo, window, cx| commands::create_tag(repo, None, window, cx)))
        .on(|| Box::new(CreateTag)).needs(&[Need::Commits]);
    RELEASE_NOTES = command("repository.release_notes", "recap.release.command", IconName::ScrollText,
        "release notes changelog log tag",
        Run::Repo(|repo, window, cx| release_notes::open(repo, None, None, window, cx)))
        .needs(&[Need::Commits]).reads();
    TAG_RELEASE_NOTES = command("tag.release_notes", "recap.release.command", IconName::ScrollText,
        "release notes changelog log tag",
        Run::Ref(|repo, info, window, cx| {
            release_notes::open(repo, None, Some(info.full_name.clone()), window, cx);
        }))
        .wants(Kind::Ref).named("recap.release.command_named").needs(&[Need::Tag]).reads().menu_only();
    CHECKPOINT = command("repository.checkpoint", "app.command.checkpoint", IconName::Save, "checkpoint snapshot",
        Run::Repo(commands::create_checkpoint))
        .on(|| Box::new(CreateCheckpoint));
    ADD_REMOTE = command("remote.add", "app.command.add_remote", IconName::Globe, "remote add",
        Run::Repo(|repo, window, cx| commands::add_remote(repo, false, window, cx)))
        .on(|| Box::new(AddRemote));
    ADD_WORKTREE = command("worktree.add", "app.command.add_worktree", IconName::FolderTree, "worktree add",
        Run::Repo(commands::add_worktree))
        .on(|| Box::new(AddWorktree)).needs(&[Need::Commits]).professional();

    // ---- Comparing two places ----
    COMPARE_BASE_COMMIT = command("compare.base_commit", "app.compare.choose_commit", IconName::Columns2, "compare diff base",
        Run::Object(commands::choose_compare_base))
        .wants(Kind::Commit).named("app.compare.set_base").reads().advanced();
    COMPARE_BASE_REF = command("compare.base_ref", "app.compare.choose_ref", IconName::Columns2, "compare diff base",
        Run::Object(commands::choose_compare_base))
        .wants(Kind::Ref).named("app.compare.set_base").reads().advanced();
    COMPARE_COMMIT = command("compare.commit", "app.compare.commit_with_base", IconName::Columns2, "compare diff commits",
        Run::Object(commands::compare_with_base))
        .wants(Kind::Commit).named("app.compare.with_base").needs(&[Need::CompareBase]).reads().advanced();
    COMPARE_REF = command("compare.ref", "app.compare.ref_with_base", IconName::Columns2, "compare diff branches",
        Run::Object(commands::compare_with_base))
        .wants(Kind::Ref).named("app.compare.with_base").needs(&[Need::CompareBase]).reads().advanced();
    COMPARE_COMMIT_FOLDER = command("compare.commit_folder", "app.compare.commit_with_folder", IconName::Columns2,
        "compare diff commit worktree",
        Run::Object(commands::compare_with_folder))
        .wants(Kind::Commit).named("app.compare.with_folder").reads().advanced();
    COMPARE_REF_FOLDER = command("compare.ref_folder", "app.compare.ref_with_folder", IconName::Columns2,
        "compare diff branch worktree",
        Run::Object(commands::compare_with_folder))
        .wants(Kind::Ref).named("app.compare.with_folder").reads().advanced();
    COMPARE_COMMIT_HEAD = command("compare.commit_head", "app.compare.commit_with_head", IconName::Columns2,
        "compare diff commit current branch head",
        Run::Object(commands::compare_with_head))
        .wants(Kind::Commit).named("app.compare.with_head").names_head().needs(&[Need::NotHead]).reads().advanced();
    COMPARE_REF_HEAD = command("compare.ref_head", "app.compare.ref_with_head", IconName::Columns2,
        "compare diff branch current branch head",
        Run::Object(commands::compare_with_head))
        .wants(Kind::Ref).named("app.compare.with_head").names_head().needs(&[Need::NotHead, Need::Commits])
        .reads().advanced();
    COMPARE_CLEAR = command("compare.clear", "app.compare.clear", IconName::Close, "compare clear base",
        Run::Repo(|repo, _, cx| commands::set_compare_base(repo, None, cx)))
        .needs(&[Need::CompareBase]).reads().advanced();

    COMPARE_FILES = command("compare.files", "diff.command.compare_files", IconName::Columns2,
        "compare diff two files any",
        Run::App(|_, window, cx| commands::compare_any_files(window, cx))).reads();
    MERGE_FILES = command("merge.files", "merging.command.files", IconName::GitMerge,
        "merge two files any filemerge opendiff",
        Run::App(|_, window, cx| commands::merge_any_files(false, window, cx))).reads();
    MERGE_THREE_FILES = command("merge.three_files", "merging.command.three_files", IconName::GitMerge,
        "merge three way files base ancestor",
        Run::App(|_, window, cx| commands::merge_any_files(true, window, cx))).reads();
    MERGE_TOOL_SETUP = command("merge.tool_setup", "merging.command.setup", IconName::Settings,
        "git mergetool difftool merge.tool diff.tool config",
        Run::App(|_, window, cx| commands::set_up_merge_tool(window, cx))).reads();
    MERGE_CONFLICT = command("merge.conflict", "merging.command.conflict", IconName::GitMerge,
        "merge window conflict three way",
        Run::Workspace(Workspace::open_merge_window)).reads();
    COMPARE_FOLDERS = command("compare.folders", "diff.command.compare_folders", IconName::FolderTree,
        "compare diff two folders directories",
        Run::App(|_, window, cx| commands::compare_any_folders(window, cx))).reads();
    COMPARE_FILE_WITH = command("compare.file_with", "diff.command.compare_with", IconName::Columns2,
        "compare diff file with another",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::compare_file_with(repo, files, window, cx));
        }))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::OnDisk]).reads();
    MERGE_FILE_WITH = command("merge.file_with", "merging.command.file_with", IconName::GitMerge,
        "merge file with another",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::merge_file_with(repo, files, window, cx));
        }))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::OnDisk]).reads();
    MERGE_FILE_REVISION = command("merge.file_revision", "merging.command.file_revision", IconName::GitMerge,
        "merge file with revision commit branch tag",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::merge_file_with_revision(repo, files, window, cx));
        }))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::OnDisk]).reads();
    COMPARE_FILE_CLIPBOARD = command("compare.file_clipboard", "diff.command.compare_clipboard", IconName::Copy,
        "compare diff file clipboard paste",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::compare_file_with_clipboard(repo, files, window, cx));
        }))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::OnDisk]).reads();

    // ---- One commit ----
    PREVIEW_COMMIT = command("commit.preview", "app.command.preview", IconName::Eye, "preview commit",
        Run::Commit(|repo, id, _, cx| commands::preview_commit(repo, id, cx)))
        .reads().menu_only();
    COPY_COMMIT = command("commit.copy_id", "app.history.copy_id", IconName::Copy, "copy commit id hash sha",
        Run::Object(|_, object, window, cx| copy(object.commits().join("\n"), window, cx)))
        .wants(Kind::Commit).many("app.history.copy_ids").reads().keys(&["secondary-shift-c"]);
    COPY_SHORT_COMMIT = command("commit.copy_short_id", "app.history.copy_short_id", IconName::Copy,
        "copy short commit id hash sha",
        Run::Commit(|_, id, window, cx| copy(crate::format::short_id(&id).to_owned(), window, cx)))
        .reads();
    COPY_MESSAGE = command("commit.copy_message", "app.history.copy_message", IconName::Copy,
        "copy commit message subject body description",
        Run::Object(|repo, object, window, cx| {
            commands::copy_commit_messages(repo, object.commits().to_vec(), window, cx);
        }))
        .wants(Kind::Commit).many("app.history.copy_messages").reads();
    COPY_LINK = command("commit.copy_link", "desktop.link.copy", IconName::Link, "copy link url gitxium",
        Run::Commit(|repo, id, window, cx| {
            let link = Link { path: repo.read(cx).path(), commit: Some(id) };
            copy(link.to_url(), window, cx);
        }))
        .reads();
    EXPORT_COMMIT = command("commit.export", "app.command.export_commit", IconName::FileDiff, "format-patch export",
        Run::Object(|repo, object, window, cx| {
            commands::export_commits(repo, object.commits().to_vec(), window, cx);
        }))
        .wants(Kind::Commit).many("patch.export_many").reads().advanced();
    ARCHIVE_COMMIT = command("commit.archive", "app.archive.commit", IconName::Archive, "archive zip tar export version",
        Run::Object(commands::archive))
        .wants(Kind::Commit).reads().advanced();
    ARCHIVE_REF = command("branch.archive", "app.archive.reference", IconName::Archive,
        "archive zip tar export branch tag release",
        Run::Object(commands::archive))
        .wants(Kind::Ref).named("app.archive.named").reads().advanced();
    EXPLAIN_COMMIT = command("commit.explain", "hosting.command.explain_commit", IconName::Sparkles, "explain ai commit",
        Run::Commit(|repo, id, window, cx| {
            explain::changes(repo, DiffSource::Commit { id }, Vec::new(), window, cx);
        }))
        .reads();
    WEB_COMMIT = command("commit.web", "hosting.command.web_commit", IconName::Globe, "browse web page commit",
        Run::Object(|repo, object, _, cx| hosting::open_page_of(repo, Some(object), cx)))
        .wants(Kind::Commit).needs(&[Need::Site]).reads();
    COMMIT_BRANCH = command("commit.branch", "app.history.branch_here", IconName::GitBranch, "branch from commit",
        Run::Commit(|repo, id, window, cx| commands::create_branch(repo, Some(id), window, cx)));
    BISECT_FROM = command("commit.bisect", "app.bisect.from_here", IconName::Search, "bisect good commit",
        Run::Commit(|repo, id, window, cx| commands::start_bisect(repo, Some(id), window, cx)))
        .professional();
    COMMIT_TAG = command("commit.tag", "app.history.tag_here", IconName::Tag, "tag commit",
        Run::Commit(|repo, id, window, cx| commands::create_tag(repo, Some(id), window, cx)));
    COMMIT_WORKTREE = command("commit.worktree", "app.history.worktree_here", IconName::FolderTree,
        "worktree add from commit",
        Run::Commit(|repo, id, _, cx| commands::add_worktree_at(repo, WorktreeFrom::Commit(id), cx)))
        .professional();
    CONTAINING = command("commit.containing", "app.containing.command", IconName::GitBranch,
        "branch tag --contains which branches include commit",
        Run::Commit(commands::show_containing))
        .reads();
    CHECKOUT_COMMIT = command("commit.checkout", "app.history.checkout", IconName::Check, "checkout detached head",
        Run::Commit(|repo, id, _, cx| commands::checkout_commit(repo, id, cx)))
        .needs(&[Need::Settled]).advanced();
    CHERRY_PICK = command("commit.cherry_pick", "app.history.cherry_pick", IconName::Cherry, "cherry-pick",
        Run::Object(|repo, object, window, cx| {
            commands::replay(repo, ReplayAction::CherryPick, object.commits().to_vec(), window, cx);
        }))
        .wants(Kind::Commit).named("app.history.cherry_pick_named").many("app.history.cherry_pick_many").names_head().needs(&[Need::Settled, Need::NotHead]).advanced();
    REVERT = command("commit.revert", "app.history.revert", IconName::Undo2, "revert",
        Run::Object(|repo, object, window, cx| {
            commands::replay(repo, ReplayAction::Revert, object.commits().to_vec(), window, cx);
        }))
        .wants(Kind::Commit).named("app.history.revert_named").many("app.history.revert_many").needs(&[Need::Settled]).advanced();
    INTEGRATE_COMMIT = command("commit.integrate", "app.history.integrate", IconName::GitMerge,
        "merge squash rebase onto commit",
        Run::Commit(commands::integrate_commit))
        .named("app.history.integrate_named").names_head().needs(&[Need::Settled, Need::NotHead]).advanced();
    REBASE_ONTO_COMMIT = command("commit.rebase_onto", "app.history.rebase_onto", IconName::GitCompareArrows,
        "rebase onto commit",
        Run::Commit(commands::rebase_onto_commit))
        .named("app.history.rebase_onto_named").names_head().needs(&[Need::Settled, Need::NotHead]).advanced();
    ORGANIZE = command("commit.organize", "app.history.organize", IconName::GripVertical,
        "interactive rebase squash fixup reword reorder drop",
        Run::Commit(commands::organize_history))
        .named("app.history.organize_named").needs(&[Need::Settled, Need::HasLater]).advanced();
    SPLIT_COMMIT = command("commit.split", "app.history.split", IconName::Scissors,
        "split divide break up commit",
        Run::Commit(commands::split_commit))
        .needs(&[Need::Settled]).advanced();
    AMEND_INTO = command("commit.amend_into", "app.history.amend_into", IconName::Pencil,
        "amend older commit staged fixup autosquash",
        Run::Commit(commands::amend_into))
        .needs(&[Need::Settled, Need::Staged]).advanced();
    REWORD = command("commit.reword", "rework.reword", IconName::Pencil, "reword amend message edit",
        Run::Commit(|repo, id, window, cx| commands::rework(repo, Wish::Reword, vec![id], window, cx)))
        .needs(&[Need::Settled]).advanced();
    SQUASH = command("commit.squash", "rework.squash", IconName::GitMerge, "squash combine meld",
        Run::Object(|repo, object, window, cx| {
            commands::rework(repo, Wish::Squash, object.commits().to_vec(), window, cx);
        }))
        .wants(Kind::Commit).many("rework.squash_many").needs(&[Need::Settled]).advanced();
    FIXUP = command("commit.fixup", "rework.fixup", IconName::GitMerge, "fixup combine discard message",
        Run::Commit(|repo, id, window, cx| commands::rework(repo, Wish::Fixup, vec![id], window, cx)))
        .needs(&[Need::Settled]).advanced();
    DROP_COMMIT = command("commit.drop", "rework.drop", IconName::Trash, "drop remove delete commit",
        Run::Object(|repo, object, window, cx| {
            commands::rework(repo, Wish::Drop, object.commits().to_vec(), window, cx);
        }))
        .wants(Kind::Commit).many("rework.drop_many").needs(&[Need::Settled]).advanced();
    // Of the selected commits. `FIX_…` are the same without a selection
    MOVE_COMMITS = command("commit.move", "fixes.move.command", IconName::GitBranch, "move commits wrong branch",
        Run::Object(|repo, object, window, cx| {
            commands::move_commits(repo, object.commits().to_vec(), window, cx);
        }))
        .wants(Kind::Commit).many("fixes.move.command").needs(&[Need::Settled, Need::OnBranch]).menu_only();
    CORRECT_AUTHOR = command("commit.author", "fixes.author.command", IconName::User, "author committer email",
        Run::Object(|repo, object, window, cx| {
            commands::correct_author(repo, object.commits().to_vec(), window, cx);
        }))
        .wants(Kind::Commit).many("fixes.author.command").needs(&[Need::Settled]).menu_only();
    RESET_SOFT = command("commit.reset_soft", "app.history.reset_soft", IconName::Undo2, "reset soft",
        Run::Commit(|repo, id, window, cx| commands::reset(repo, id, ResetMode::Soft, window, cx)))
        .advanced();
    RESET_MIXED = command("commit.reset_mixed", "app.history.reset_mixed", IconName::Undo2, "reset mixed",
        Run::Commit(|repo, id, window, cx| commands::reset(repo, id, ResetMode::Mixed, window, cx)))
        .needs(&[Need::Worktree]).advanced();
    RESET_HARD = command("commit.reset_hard", "app.history.reset_hard", IconName::Undo2, "reset hard",
        Run::Commit(|repo, id, window, cx| commands::reset(repo, id, ResetMode::Hard, window, cx)))
        .needs(&[Need::Worktree]).danger().advanced();
    RESTORE_VERSION = command("commit.restore_version", "app.history.restore_version", IconName::ArchiveRestore,
        "restore version checkout files",
        Run::Commit(commands::restore_version))
        .needs(&[Need::Settled]);

    // ---- Mistakes in commits that were not pushed yet ----
    FIX_BRANCH = command("fix.move_commits", "fixes.move.command", IconName::GitBranch,
        "move commits wrong branch cherry-pick reset",
        Run::Repo(|repo, window, cx| commands::move_commits(repo, vec![], window, cx)))
        .needs(&[Need::Settled, Need::OnBranch, Need::Commits]);
    FIX_AUTHOR = command("fix.author", "fixes.author.command", IconName::User,
        "author committer email reset-author filter-branch",
        Run::Repo(|repo, window, cx| commands::correct_author(repo, vec![], window, cx)))
        .needs(&[Need::Settled, Need::Commits]);
    FIX_FILE = command("fix.take_out_file", "fixes.file.command", IconName::Trash,
        "secret password key large file filter-repo bfg GH001 remove from history",
        Run::Repo(|repo, window, cx| commands::take_out_file(repo, None, window, cx)))
        .needs(&[Need::Settled, Need::Commits]);

    // ---- One branch, remote branch or tag ----
    PREVIEW_REF = command("branch.preview", "app.command.preview", IconName::Eye, "preview branch tag",
        Run::Ref(|repo, info, _, cx| commands::preview_commit(repo, info.target.clone(), cx)))
        .reads().menu_only();
    SWITCH = command("branch.switch", "app.branch.switch", IconName::GitBranch, "switch checkout branch uncommitted changes overwritten",
        Run::Ref(commands::switch_to))
        .needs(&[Need::Branch, Need::NotHead, Need::FreeBranch, Need::Settled]);
    CHECKOUT_TAG = command("tag.checkout", "app.tag.checkout", IconName::Tag, "checkout tag",
        Run::Ref(|repo, info, _, cx| commands::checkout_commit(repo, info.target.clone(), cx)))
        .needs(&[Need::Tag, Need::Settled]).advanced();
    REF_BRANCH = command("branch.from", "app.branch.from", IconName::GitBranch, "branch from",
        Run::Ref(|repo, info, window, cx| {
            commands::create_branch(repo, Some(info.name.clone()), window, cx);
        }))
        .named("app.branch.from_named");
    REF_TAG = command("branch.tag", "app.branch.tag_here", IconName::Tag, "tag branch tip",
        Run::Ref(|repo, info, window, cx| commands::create_tag(repo, Some(info.target.clone()), window, cx)))
        .named("app.branch.tag_here_named");
    REF_WORKTREE = command("branch.worktree", "app.branch.worktree", IconName::FolderTree,
        "worktree add checkout branch",
        Run::Ref(|repo, info, _, cx| commands::add_worktree_at(repo, WorktreeFrom::Branch(info.clone()), cx)))
        .named("app.branch.worktree_named").needs(&[Need::Branch, Need::NotHead, Need::FreeBranch, Need::Commits])
        .professional();
    INTEGRATE = command("branch.integrate", "app.branch.integrate", IconName::GitMerge,
        "merge squash rebase fast-forward no-ff branch",
        Run::Ref(|repo, info, window, cx| {
            // A short name would mean the tag when a branch and a tag share it
            commands::integrate(repo, info.full_name.clone(), window, cx);
        }))
        .named("app.branch.integrate_named").names_head().needs(&[Need::NotHead, Need::Settled, Need::Commits]);
    REBASE_ONTO = command("branch.rebase_onto", "app.branch.rebase_onto", IconName::GitCompareArrows,
        "rebase onto branch",
        Run::Ref(|repo, info, window, cx| commands::rebase_onto(repo, info.full_name.clone(), window, cx)))
        .named("app.branch.rebase_onto_named").names_head()
        .needs(&[Need::NotHead, Need::Settled, Need::Commits]).advanced();
    SWITCH_AND_REBASE = command("branch.switch_rebase", "app.branch.switch_rebase", IconName::GitCompareArrows,
        "checkout switch and rebase onto current branch",
        Run::Ref(|repo, info, window, cx| commands::switch_and_rebase(repo, info.name.clone(), window, cx)))
        .named("app.branch.switch_rebase_named").names_head()
        .needs(&[Need::LocalBranch, Need::NotHead, Need::FreeBranch, Need::OnBranch, Need::Settled, Need::Commits])
        .advanced();
    RENAME_BRANCH = command("branch.rename", "app.branch.rename", IconName::Pencil, "rename branch",
        Run::Ref(|repo, info, window, cx| commands::rename_branch(repo, info.name.clone(), window, cx)))
        .needs(&[Need::LocalBranch]);
    SET_UPSTREAM = command("branch.set_upstream", "app.branch.set_upstream", IconName::Globe, "upstream track",
        Run::Ref(commands::set_upstream))
        .needs(&[Need::LocalBranch]).advanced();
    COPY_REF = command("branch.copy_name", "app.branch.copy_name", IconName::Copy, "copy branch tag name",
        Run::Ref(|_, info, window, cx| copy(info.name.clone(), window, cx)))
        .reads();
    WEB_REF = command("branch.web", "hosting.command.web_branch", IconName::Globe, "browse web page branch",
        Run::Object(|repo, object, _, cx| hosting::open_page_of(repo, Some(object), cx)))
        .wants(Kind::Ref).needs(&[Need::Site]).reads();
    COPY_REF_COMMIT = command("branch.copy_commit", "app.branch.copy_commit", IconName::Copy,
        "copy commit id of branch tag rev-parse",
        Run::Ref(|_, info, window, cx| copy(info.target.clone(), window, cx)))
        .reads();
    COPY_TAG_MESSAGE = command("tag.copy_message", "app.tag.copy_message", IconName::Copy,
        "copy tag message annotation",
        Run::Ref(|repo, info, window, cx| commands::copy_tag_message(repo, info.name.clone(), window, cx)))
        .needs(&[Need::Tag]).reads();
    PUSH_TAG = command("tag.push", "app.tag.push_one", IconName::ArrowUpToLine, "push tag",
        Run::Object(|repo, object, window, cx| {
            if let Object::Ref { info, remote } = object {
                commands::push_one_tag(repo, info.name.clone(), remote.clone(), window, cx);
            }
        }))
        .wants(Kind::Ref).needs(&[Need::Tag, Need::Idle]).danger().advanced();
    DELETE_REF = command("branch.delete", "app.branch.delete", IconName::Trash, "delete branch tag",
        Run::Ref(commands::delete_ref))
        .named("app.branch.delete_named").needs(&[Need::NotHead, Need::FreeBranch, Need::Idle]);

    // ---- One remote ----
    FETCH_REMOTE = command("remote.fetch", "app.remote.fetch_one", IconName::CloudDownload, "fetch remote",
        Run::Object(|repo, object, window, cx| {
            if let Object::Remote(remote) = object {
                commands::fetch(repo, Some(remote.name.clone()), window, cx);
            }
        }))
        .wants(Kind::Remote).named("app.remote.fetch").needs(&[Need::Idle]);
    EDIT_REMOTE = command("remote.edit", "app.remote.edit", IconName::Pencil, "remote set-url edit",
        Run::Object(|repo, object, window, cx| {
            if let Object::Remote(remote) = object {
                commands::edit_remote(repo, remote.name.clone(), remote.fetch_url.clone(), window, cx);
            }
        }))
        .wants(Kind::Remote);
    COPY_REMOTE = command("remote.copy_url", "app.remote.copy_url", IconName::Copy, "copy remote url",
        Run::Object(|_, object, window, cx| {
            if let Object::Remote(remote) = object {
                copy(remote.fetch_url.clone(), window, cx);
            }
        }))
        .wants(Kind::Remote).reads();
    WEB_REMOTE = command("remote.web", "hosting.command.web_remote", IconName::Globe, "browse web page remote",
        Run::Object(|repo, object, _, cx| hosting::open_page_of(repo, Some(object), cx)))
        .wants(Kind::Remote).needs(&[Need::Site]).reads();
    REMOVE_REMOTE = command("remote.remove", "app.remote.remove", IconName::Trash, "remote remove delete",
        Run::Object(|repo, object, window, cx| {
            if let Object::Remote(remote) = object {
                commands::remove_remote(repo, remote.name.clone(), window, cx);
            }
        }))
        .wants(Kind::Remote).danger();

    // ---- One stash ----
    PREVIEW_STASH = command("stash.preview", "app.command.preview", IconName::Eye, "preview stash",
        Run::Object(|repo, object, _, cx| {
            if let Object::Stash(stash) = object {
                commands::preview_stash(repo, stash, cx);
            }
        }))
        .wants(Kind::Stash).reads().menu_only();
    POP_STASH = command("stash.pop", "app.stash.pop", IconName::ArchiveRestore, "stash pop",
        Run::Object(|repo, object, _, cx| {
            if let Object::Stash(stash) = object {
                commands::apply_stash(repo, stash, true, cx);
            }
        }))
        .wants(Kind::Stash).needs(&[Need::NoConflicts]);
    APPLY_STASH = command("stash.apply", "app.stash.apply", IconName::ArchiveRestore, "stash apply",
        Run::Object(|repo, object, _, cx| {
            if let Object::Stash(stash) = object {
                commands::apply_stash(repo, stash, false, cx);
            }
        }))
        .wants(Kind::Stash).needs(&[Need::NoConflicts]);
    TAKE_FROM_STASH = command("stash.take_file", "app.stash.take", IconName::File, "stash restore one file",
        Run::Object(|repo, object, window, cx| {
            if let Object::Stash(stash) = object {
                commands::take_from_stash(repo, stash, window, cx);
            }
        }))
        .wants(Kind::Stash);
    BRANCH_FROM_STASH = command("stash.branch", "app.stash.branch", IconName::GitBranch, "stash branch",
        Run::Object(|repo, object, window, cx| {
            if let Object::Stash(stash) = object {
                commands::branch_from_stash(repo, stash, window, cx);
            }
        }))
        .wants(Kind::Stash).needs(&[Need::Settled]).advanced();
    DROP_STASH = command("stash.drop", "app.stash.drop", IconName::Trash, "stash drop delete",
        Run::Object(|repo, object, _, cx| commands::drop_stashes(repo, object.stashes(), cx)))
        .wants(Kind::Stash).many("repo.stash.drop_many");

    COPY_STASH = command("stash.copy_id", "app.stash.copy_id", IconName::Copy, "copy stash id hash sha",
        Run::Object(|_, object, window, cx| {
            if let Object::Stash(stash) = object {
                copy(stash.id.clone(), window, cx);
            }
        }))
        .wants(Kind::Stash).reads();

    COPY_STASH_MESSAGE = command("stash.copy_message", "app.stash.copy_message", IconName::Copy,
        "copy stash message description",
        Run::Object(|_, object, window, cx| {
            if let Object::Stash(stash) = object {
                // As the list shows it, without the branch that Git puts in front
                copy(crate::format::stash_title(&stash.message), window, cx);
            }
        }))
        .wants(Kind::Stash).reads();

    // ---- One worktree ----
    COPY_WORKTREE_PATH = command("worktree.copy_path", "app.worktree.copy_path", IconName::Copy,
        "copy worktree path",
        Run::Object(|_, object, window, cx| {
            if let Object::Worktree(worktree) = object {
                copy(worktree.path.display().to_string(), window, cx);
            }
        }))
        .wants(Kind::Worktree).reads().professional();
    OPEN_WORKTREE = command("worktree.open", "app.worktree.open", IconName::FolderOpen, "worktree open",
        Run::Tabs(|shell, object, window, cx| {
            if let Object::Worktree(worktree) = object {
                shell.open(worktree.path.clone(), window, cx);
            }
        }))
        .wants(Kind::Worktree).within(Scope::Repository).needs(&[Need::OtherWorktree]).reads().professional();
    REVEAL_WORKTREE = command("worktree.reveal", "app.worktree.reveal", IconName::FolderOpen,
        "worktree reveal finder explorer",
        Run::Object(|_, object, _, cx| {
            if let Object::Worktree(worktree) = object {
                cx.reveal_path(&worktree.path);
            }
        }))
        .wants(Kind::Worktree).reads().professional();
    REMOVE_WORKTREE = command("worktree.remove", "app.worktree.remove", IconName::Trash, "worktree remove delete",
        Run::Object(|repo, object, window, cx| {
            if let Object::Worktree(worktree) = object {
                commands::remove_worktree(repo, worktree, window, cx);
            }
        }))
        .wants(Kind::Worktree).needs(&[Need::LinkedWorktree, Need::OtherWorktree]).danger().professional();

    MOVE_WORKTREE = command("worktree.move", "repo.worktree.move", IconName::FolderTree, "worktree move",
        Run::Object(|repo, object, window, cx| {
            if let Object::Worktree(worktree) = object {
                commands::move_worktree(repo, worktree, window, cx);
            }
        }))
        .wants(Kind::Worktree).needs(&[Need::LinkedWorktree, Need::OtherWorktree]).professional();
    LOCK_WORKTREE = command("worktree.lock", "repo.worktree.lock", IconName::ShieldAlert, "worktree lock",
        Run::Object(|repo, object, window, cx| {
            if let Object::Worktree(worktree) = object {
                commands::lock_worktree(repo, worktree, window, cx);
            }
        }))
        .wants(Kind::Worktree).needs(&[Need::LinkedWorktree, Need::UnlockedWorktree]).professional();
    UNLOCK_WORKTREE = command("worktree.unlock", "repo.worktree.unlock", IconName::ShieldAlert, "worktree unlock",
        Run::Object(|repo, object, _, cx| {
            if let Object::Worktree(worktree) = object {
                commands::unlock_worktree(repo, worktree, cx);
            }
        }))
        .wants(Kind::Worktree).needs(&[Need::LinkedWorktree, Need::LockedWorktree]).professional();
    DETACH_WORKTREE = command("worktree.detach", "repo.worktree.detach", IconName::GitCommitHorizontal,
        "worktree detach head",
        Run::Object(|repo, object, _, cx| {
            if let Object::Worktree(worktree) = object {
                commands::detach_worktree(repo, worktree, cx);
            }
        }))
        .wants(Kind::Worktree).professional();
    REPAIR_WORKTREES = command("worktree.repair", "repo.worktree.repair", IconName::FolderTree, "worktree repair",
        Run::Repo(commands::repair_worktrees))
        .professional();
    PRUNE_WORKTREES = command("worktree.prune", "repo.worktree.prune", IconName::Trash, "worktree prune",
        Run::Repo(commands::prune_worktrees))
        .professional();

    // ---- Changes on the way between branches, and a remote branch that was replaced ----
    PUT_BACK = command("changes.put_back", "branch_sync.put_back.command", IconName::ArchiveRestore,
        "stash pop restore switch branch waiting changes",
        Run::Repo(commands::put_back))
        .needs(&[Need::Waiting, Need::Settled]);
    TAKE_NEW = command("repository.take_new", "branch_sync.rewritten.command", IconName::ArrowDownToLine,
        "force push rewritten upstream diverged rebase onto fork point reset",
        Run::Repo(commands::sync))
        .needs(&[Need::Idle, Need::Settled, Need::OnBranch, Need::Rewritten]);

    // ---- Several branches and tags ----
    TIDY_BRANCHES = command("branch.tidy", "repo.tidy.command", IconName::GitBranch,
        "delete merged squash-merged rebase-merged branches cleanup prune gone",
        Run::Repo(commands::tidy_branches))
        .needs(&[Need::Commits]).professional();
    DELETE_GONE = command("branch.delete_gone", "repo.gone.command", IconName::Trash,
        "delete branches upstream gone prune cleanup",
        Run::Repo(commands::delete_gone_branches))
        .needs(&[Need::Idle, Need::Commits]).danger().professional();
    PULL_BRANCHES = command("branch.pull_all", "repo.pull.all", IconName::ArrowDownToLine,
        "pull all branches fast-forward update",
        Run::Repo(commands::pull_all_branches))
        .needs(&[Need::Idle, Need::Commits]).professional();
    REFS_PULL = command("refs.pull", "repo.refs.pull", IconName::ArrowDownToLine, "pull branches fast-forward",
        Run::Object(|repo, object, _, cx| {
            if let Object::Refs(refs) = object {
                commands::pull_refs(repo, refs, cx);
            }
        }))
        .wants(Kind::Refs).named("repo.refs.pull_named").needs(&[Need::LocalBranch, Need::OnRemotes, Need::Idle])
        .professional().menu_only();
    REFS_PUSH = command("refs.push", "repo.refs.push", IconName::ArrowUpToLine, "push branches tags",
        Run::Object(|repo, object, window, cx| {
            if let Object::Refs(refs) = object {
                commands::push_refs(repo, refs, window, cx);
            }
        }))
        .wants(Kind::Refs).named("repo.refs.push_named").needs(&[Need::Local, Need::Idle]).danger().professional().menu_only();
    REFS_FETCH = command("refs.fetch", "repo.refs.fetch", IconName::CloudDownload, "fetch branches",
        Run::Object(|repo, object, _, cx| {
            if let Object::Refs(refs) = object {
                commands::fetch_refs(repo, refs, cx);
            }
        }))
        .wants(Kind::Refs).named("app.remote.fetch").needs(&[Need::OnRemotes, Need::Idle]).professional().menu_only();
    REFS_INTEGRATE = command("refs.integrate", "repo.refs.integrate", IconName::GitMerge, "merge rebase squash branch",
        Run::Object(|repo, object, window, cx| {
            if let Object::Refs(refs) = object && let [info] = &refs[..] {
                commands::integrate(repo, info.full_name.clone(), window, cx);
            }
        }))
        .wants(Kind::Refs).named("app.branch.integrate_named").names_head()
        .needs(&[Need::OneRef, Need::NotHead, Need::Settled, Need::Commits]).professional().menu_only();
    REFS_DELETE = command("refs.delete", "repo.refs.delete", IconName::Trash, "delete branches tags",
        Run::Object(|repo, object, _, cx| {
            if let Object::Refs(refs) = object {
                commands::delete_refs(repo, refs, cx);
            }
        }))
        .wants(Kind::Refs).named("app.branch.delete_named").needs(&[Need::OneSide, Need::Idle]).danger().professional().menu_only();
    DELETE_REMOTE_TAG = command("tag.delete_remote", "repo.tag.delete_remote", IconName::Trash,
        "delete remote tag push --delete",
        Run::Object(|repo, object, window, cx| {
            if let Object::Ref { info, remote } = object {
                commands::delete_remote_tag(repo, info.name.clone(), remote.clone(), window, cx);
            }
        }))
        .wants(Kind::Ref).needs(&[Need::Tag, Need::Idle]).danger().professional();

    // ---- Transfers with options, and parts of a repository ----
    FETCH_OPTIONS = command("repository.fetch_options", "repo.fetch.command", IconName::CloudDownload,
        "fetch prune tags remote",
        Run::Repo(commands::fetch_with_options))
        .needs(&[Need::Idle]).professional();
    PULL_OPTIONS = command("repository.pull_options", "repo.pull.command", IconName::ArrowDownToLine,
        "pull no-ff autostash rebase",
        Run::Repo(commands::pull_with_options))
        .needs(&[Need::Idle, Need::Settled, Need::OnBranch, Need::Upstream]).professional();
    UNSHALLOW = command("repository.unshallow", "repo.shallow.command", IconName::CloudDownload,
        "unshallow depth complete history",
        Run::Repo(commands::complete_history))
        .needs(&[Need::Idle]).professional();
    SPARSE = command("repository.sparse", "repo.sparse.command", IconName::FolderTree, "sparse checkout cone folders",
        Run::Repo(commands::edit_sparse))
        .needs(&[Need::Idle, Need::Commits, Need::Settled]).professional();
    SPARSE_OFF = command("repository.sparse_off", "repo.sparse.off", IconName::FolderTree, "sparse checkout disable",
        Run::Repo(|repo, _, cx| commands::disable_sparse(repo, cx)))
        .needs(&[Need::Idle, Need::Settled]).professional();
    MAINTENANCE = command("repository.maintenance", "repo.maintenance.title", IconName::Archive,
        "gc repack commit-graph pack-refs maintenance",
        Run::Repo(commands::maintain))
        .needs(&[Need::Idle]).reads().professional();
    LFS = command("repository.lfs", "repo.lfs.title", IconName::File, "lfs large files track lock",
        Run::Repo(commands::show_lfs))
        .reads().professional();

    // ---- Git Flow ----
    FLOW_INIT = command("flow.init", "repo.flow.init", IconName::GitBranch, "git flow init",
        Run::Repo(commands::flow_init))
        .needs(&[Need::Commits]).professional();
    FLOW_START = command("flow.start", "repo.flow.start", IconName::GitBranch,
        "git flow start feature release hotfix",
        Run::Repo(commands::flow_start))
        .needs(&[Need::Flow, Need::Settled]).professional();
    FLOW_FINISH = command("flow.finish", "repo.flow.finish", IconName::GitMerge,
        "git flow finish feature release hotfix",
        Run::Ref(commands::flow_finish))
        .named("repo.flow.finish_named").needs(&[Need::Flow, Need::FlowBranch, Need::Settled]).professional();
    FLOW_CONTINUE = command("flow.continue", "repo.flow.continue", IconName::Check, "git flow continue",
        Run::Repo(|repo, _, cx| commands::flow_continue(repo, cx)))
        .needs(&[Need::FlowPending, Need::NoConflicts]).professional();
    FLOW_ABORT = command("flow.abort", "repo.flow.abort", IconName::Close, "git flow abort",
        Run::Repo(|repo, _, cx| commands::flow_abort(repo, cx)))
        .needs(&[Need::FlowPending]).professional();

    // ---- Submodules ----
    ADD_SUBMODULE = command("submodule.add", "repo.submodule.add", IconName::Plus, "submodule add",
        Run::Repo(commands::add_submodule))
        .needs(&[Need::Worktree, Need::Idle]).professional();
    UPDATE_SUBMODULES = command("submodule.update_all", "repo.submodule.update_all", IconName::CloudDownload,
        "submodule update init recursive",
        Run::Repo(|repo, _, cx| commands::update_submodules(repo, Vec::new(), cx)))
        .needs(&[Need::Submodules, Need::Idle]).professional();
    UPDATE_SUBMODULES_LATEST = command("submodule.update_all_latest", "repo.submodule.update_all_latest",
        IconName::ArrowDownToLine, "submodule update remote latest",
        Run::Repo(|repo, _, cx| commands::update_submodules_to_latest(repo, Vec::new(), cx)))
        .needs(&[Need::Submodules, Need::Idle]).professional();
    FETCH_SUBMODULES = command("submodule.fetch_all", "repo.submodule.fetch_all", IconName::RefreshCw,
        "submodule foreach fetch",
        Run::Repo(|repo, _, cx| commands::fetch_submodules(repo, cx)))
        .needs(&[Need::Submodules, Need::Idle]).reads().professional();
    SYNC_SUBMODULES = command("submodule.sync_all", "repo.submodule.sync_all", IconName::Globe, "submodule sync url",
        Run::Repo(|repo, _, cx| commands::sync_submodules(repo, Vec::new(), cx)))
        .needs(&[Need::Submodules]).professional();
    OPEN_SUBMODULE = command("submodule.open", "repo.submodule.open", IconName::FolderOpen, "submodule open",
        Run::Page(|view, object, window, cx| {
            if let Object::Submodule(module) = object {
                view.open_folder(&module.path, window, cx);
            }
        }))
        .wants(Kind::Submodule).needs(&[Need::Downloaded]).reads().professional();
    UPDATE_SUBMODULE = command("submodule.update", "repo.submodule.update", IconName::CloudDownload, "submodule update",
        Run::Object(|repo, object, _, cx| {
            if let Object::Submodule(module) = object {
                commands::update_submodules(repo, vec![module.path.clone()], cx);
            }
        }))
        .wants(Kind::Submodule).needs(&[Need::Downloaded, Need::Idle]).professional();
    UPDATE_SUBMODULE_LATEST = command("submodule.update_latest", "repo.submodule.update_latest", IconName::ArrowDownToLine, "submodule update remote latest",
        Run::Object(|repo, object, _, cx| {
            if let Object::Submodule(module) = object {
                commands::update_submodules_to_latest(repo, vec![module.path.clone()], cx);
            }
        }))
        .wants(Kind::Submodule).needs(&[Need::Downloaded, Need::Idle]).professional();
    INIT_SUBMODULE = command("submodule.init", "repo.submodule.init", IconName::CloudDownload, "submodule init update",
        Run::Object(|repo, object, _, cx| {
            if let Object::Submodule(module) = object {
                commands::update_submodules(repo, vec![module.path.clone()], cx);
            }
        }))
        .wants(Kind::Submodule).needs(&[Need::NotDownloaded, Need::Idle]).professional();
    SYNC_SUBMODULE = command("submodule.sync", "repo.submodule.sync", IconName::Globe, "submodule sync url",
        Run::Object(|repo, object, _, cx| {
            if let Object::Submodule(module) = object {
                commands::sync_submodules(repo, vec![module.path.clone()], cx);
            }
        }))
        .wants(Kind::Submodule).professional();
    EDIT_SUBMODULE = command("submodule.edit", "repo.submodule.edit", IconName::Pencil, "submodule set-url set-branch",
        Run::Object(|repo, object, window, cx| {
            if let Object::Submodule(module) = object {
                commands::edit_submodule(repo, module, window, cx);
            }
        }))
        .wants(Kind::Submodule).professional();
    SUBMODULE_COMMITS = command("submodule.commits", "repo.submodule.commits", IconName::GitCommitHorizontal, "submodule log commits pointer",
        Run::Object(|repo, object, _, cx| {
            if let Object::Submodule(module) = object {
                commands::show_submodule_commits(repo, module, cx);
            }
        }))
        .wants(Kind::Submodule).needs(&[Need::Downloaded]).reads().professional();
    COPY_SUBMODULE_PATH = command("submodule.copy_path", "repo.submodule.copy_path", IconName::Copy, "copy submodule path",
        Run::Object(|_, object, window, cx| {
            if let Object::Submodule(module) = object {
                copy(module.path.clone(), window, cx);
            }
        }))
        .wants(Kind::Submodule).reads().professional();
    COPY_SUBMODULE_URL = command("submodule.copy_url", "repo.submodule.copy_url", IconName::Copy, "copy submodule url",
        Run::Object(|_, object, window, cx| {
            if let Object::Submodule(module) = object {
                copy(module.url.clone(), window, cx);
            }
        }))
        .wants(Kind::Submodule).reads().professional();
    REVEAL_SUBMODULE = command("submodule.reveal", "repo.submodule.reveal", IconName::FolderOpen, "submodule reveal finder explorer",
        Run::Object(|repo, object, _, cx| {
            if let Object::Submodule(module) = object {
                cx.reveal_path(&repo.read(cx).path().join(&module.path));
            }
        }))
        .wants(Kind::Submodule).reads().professional();
    SUBMODULE_TERMINAL = command("submodule.terminal", "repo.submodule.terminal", IconName::SquareTerminal,
        "terminal submodule",
        Run::Page(Workspace::terminal_for))
        .wants(Kind::Submodule).needs(&[Need::Downloaded]).reads().professional();
    DEINIT_SUBMODULE = command("submodule.deinit", "repo.submodule.deinit", IconName::Eraser, "submodule deinit",
        Run::Object(|repo, object, _, cx| {
            if let Object::Submodule(module) = object {
                commands::deinit_submodule(repo, module, cx);
            }
        }))
        .wants(Kind::Submodule).needs(&[Need::Downloaded, Need::Idle]).danger().professional();
    REMOVE_SUBMODULE = command("submodule.remove", "repo.submodule.remove", IconName::Trash, "submodule remove delete rm",
        Run::Object(|repo, object, _, cx| {
            if let Object::Submodule(module) = object {
                commands::remove_submodule(repo, module, cx);
            }
        }))
        .wants(Kind::Submodule).needs(&[Need::Idle]).danger().professional();
    POINTER_CHANGE = command("file.submodule_commits", "repo.submodule.commits", IconName::GitCommitHorizontal,
        "submodule log commits pointer",
        Run::Object(|repo, object, _, cx| with_files(object, |files| commands::show_pointer_change(repo, files, cx))))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::SubmoduleFile]).reads().professional().menu_only();

    // ---- The operation journal ----
    UNDO_ENTRY = command("journal.undo", "app.journal.undo_step", IconName::Undo2, "undo step",
        Run::Object(|repo, object, window, cx| {
            if let Object::Entry(id) = object {
                commands::undo_entry(repo, id.clone(), window, cx);
            }
        }))
        .wants(Kind::Entry).needs(&[Need::NextEntry]).menu_only();
    RESTORE_ENTRY = command("journal.restore", "app.journal.restore_before", IconName::ArchiveRestore,
        "restore snapshot checkpoint reset",
        Run::Object(|repo, object, window, cx| {
            if let Object::Entry(id) = object {
                commands::restore_snapshot(repo, id.clone(), window, cx);
            }
        }))
        .wants(Kind::Entry).needs(&[Need::UndoableEntry]);

    COPY_ENTRY = command("journal.copy_id", "app.journal.copy_id", IconName::Copy, "copy operation id",
        Run::Object(|_, object, window, cx| {
            if let Object::Entry(id) = object {
                copy(id.clone(), window, cx);
            }
        }))
        .wants(Kind::Entry).reads().menu_only();

    // ---- Files ----
    PREVIEW_FILES = command("file.preview", "app.command.preview", IconName::Eye, "preview file",
        Run::Page(|view, object, window, cx| with_files(object, |files| view.preview_files(files, window, cx))))
        .wants(Kind::Files).reads().menu_only();
    INCLUDE = command("changes.include", "app.simple.include_file", IconName::Check, "include in commit",
        Run::Page(|view, object, _, cx| with_files(object, |files| view.include(files, Include::Yes, cx))))
        .wants(Kind::Files).needs(&[Need::FromWorktree]).menu_only().meanwhile();
    LEAVE_OUT = command("changes.leave_out", "app.simple.leave_out", IconName::Minus, "exclude from commit",
        Run::Page(|view, object, _, cx| with_files(object, |files| view.include(files, Include::No, cx))))
        .wants(Kind::Files).needs(&[Need::FromWorktree]).menu_only().meanwhile();
    INCLUDE_ONLY = command("changes.include_only", "app.simple.include_only", IconName::Check,
        "commit only this file",
        Run::Page(|view, object, _, cx| with_files(object, |files| view.include(files, Include::Only, cx))))
        .wants(Kind::Files).needs(&[Need::FromWorktree]).menu_only().meanwhile();
    DISCARD_CHANGES = command("changes.discard_all_of", "app.simple.discard_changes", IconName::Undo2,
        "discard restore",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::discard(repo, files.paths(), true, window, cx));
        }))
        .wants(Kind::Files).needs(&[Need::FromWorktree, Need::Unconflicted]).menu_only();
    BLAME_LINE = command("file.blame_line", "app.file.blame_line", IconName::User, "blame line",
        Run::Page(|view, object, window, cx| with_files(object, |files| view.show_blame(files, window, cx))))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::Recorded, Need::OnDisk, Need::KnownLine])
        .reads().advanced().menu_only();
    STAGE_FILES = command("changes.stage", "app.changes.stage", IconName::Plus, "stage add index",
        Run::Object(|repo, object, _, cx| with_files(object, |files| commands::stage(repo, files.paths(), cx))))
        .wants(Kind::Files).named("app.changes.stage_files").needs(&[Need::FromUnstaged]).advanced().meanwhile();
    UNSTAGE_FILES = command("changes.unstage", "app.changes.unstage", IconName::Minus, "unstage index reset",
        Run::Object(|repo, object, _, cx| with_files(object, |files| commands::unstage(repo, files.paths(), cx))))
        .wants(Kind::Files).named("app.changes.unstage_files").needs(&[Need::FromStaged]).advanced().meanwhile();
    DISCARD_ALL = command("changes.discard_all", "history_bar.discard_all", IconName::Eraser,
        "discard all reset hard clean restore",
        Run::Repo(commands::discard_all))
        .needs(&[Need::NoConflicts, Need::Changes]).advanced();
    DISCARD_FILES = command("changes.discard", "app.changes.discard", IconName::Trash, "discard restore checkout",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::discard(repo, files.paths(), false, window, cx));
        }))
        .wants(Kind::Files).named("app.changes.discard_files").needs(&[Need::FromUnstaged]).advanced();
    DELETE_FILES = command("changes.delete", "app.changes.delete", IconName::Trash, "delete remove clean untracked",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::discard(repo, files.paths(), false, window, cx));
        }))
        .wants(Kind::Files).named("app.changes.delete_files").needs(&[Need::FromUnstaged, Need::Untracked])
        .advanced().menu_only();
    IGNORE_FILE = command("file.ignore", "app.command.ignore", IconName::EyeOff, "ignore gitignore exclude",
        Run::Object(|repo, object, window, cx| with_files(object, |files| {
            if let Some(file) = files.single() {
                commands::ignore_file(repo, file.path.clone(), window, cx);
            }
        })))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::Untracked]);
    // Files that should not bother anybody
    KEEP_LOCAL = command("local.keep", "local.command.keep", IconName::EyeOff,
        "skip-worktree assume-unchanged local only config never commit",
        Run::Object(|repo, object, _, cx| with_files(object, |files| {
            commands::keep_local(repo, files.files.iter().map(|file| file.path.clone()).collect(), cx);
        })))
        .many("local.command.keep_many")
        .wants(Kind::Files).needs(&[Need::Uncommitted, Need::Recorded, Need::Unconflicted]);
    LOCAL_FILES = command("local.files", "local.command.files", IconName::EyeOff,
        "skip-worktree local only hidden changes",
        Run::Repo(commands::show_local_files)).needs(&[Need::Worktree]).reads();
    UNTRACK_FILES = command("local.untrack_files", "local.command.untrack_files", IconName::EyeOff,
        "git rm cached untrack",
        Run::Object(|repo, object, _, cx| with_files(object, |files| {
            commands::untrack(repo, files.files.iter().map(|file| file.path.clone()).collect(), None, cx);
        })))
        .many("local.command.untrack_many")
        .wants(Kind::Files).needs(&[Need::Uncommitted, Need::Recorded, Need::Unconflicted, Need::OnDisk]);
    UNTRACK = command("local.untrack", "local.command.untrack", IconName::EyeOff,
        "git rm cached untrack node_modules env tracked ignored gitignore",
        Run::Repo(commands::show_untrack)).needs(&[Need::Worktree]);
    PHANTOMS = command("local.phantoms", "local.command.phantoms", IconName::FileDiff,
        "line endings crlf lf autocrlf filemode chmod permission mode",
        Run::Repo(commands::show_phantoms)).needs(&[Need::Worktree]);
    CHECK_LOCK = command("local.unlock", "local.command.unlock", IconName::TriangleAlert,
        "index.lock lock file exists stale locked another git process",
        Run::Repo(|repo, _, cx| commands::check_lock(repo, None, None, cx)));
    STASH_FILES = command("changes.stash", "app.command.stash_files", IconName::Archive, "stash push path",
        Run::Object(|repo, object, window, cx| with_files(object, |files| {
            commands::stash_files(repo, files.paths(), window, cx);
        })))
        .wants(Kind::Files).needs(&[Need::NoConflicts, Need::Commits, Need::Uncommitted]);
    EXPORT_FILES = command("changes.export", "app.command.export_files", IconName::FileDiff, "export patch diff",
        Run::Object(|repo, object, window, cx| with_files(object, |files| {
            let paths = files.paths();
            let source = if files.source == FileSource::Staged {
                PatchSource::Staged { paths }
            } else {
                PatchSource::Unstaged { paths }
            };
            commands::export_patch(repo, source, &object.name(), window, cx);
        })))
        .wants(Kind::Files).needs(&[Need::Uncommitted, Need::Recorded]).reads().advanced();
    EXPLAIN_FILES = command("file.explain", "hosting.command.explain_files", IconName::Sparkles, "explain ai file",
        Run::Object(|repo, object, window, cx| with_files(object, |files| {
            let source = match &files.source {
                FileSource::Unstaged | FileSource::Conflicts => DiffSource::Unstaged,
                FileSource::Staged => DiffSource::Staged,
                FileSource::Worktree => DiffSource::Worktree,
                FileSource::Commit(id) | FileSource::Tree(id) => DiffSource::Commit { id: id.clone() },
            };
            explain::changes(repo, source, files.paths(), window, cx);
        })))
        .wants(Kind::Files).reads();
    WEB_FILE = command("file.web", "hosting.command.web_file", IconName::Globe, "browse web page file blob",
        Run::Object(|repo, object, _, cx| hosting::open_page_of(repo, Some(object), cx)))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::Recorded, Need::Site]).reads();
    BLAME = command("file.blame", "app.file.blame", IconName::User, "blame annotate",
        Run::Page(|view, object, window, cx| with_files(object, |files| view.show_blame(files, window, cx))))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::Recorded, Need::OnDisk]).reads().advanced();
    FILE_HISTORY = command("file.history", "app.file.history", IconName::Clock, "file history log follow",
        Run::Page(|view, object, window, cx| with_files(object, |files| view.show_file_history(files, window, cx))))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::Recorded]).reads().advanced();
    LINE_HISTORY = command("file.line_history", "app.lines.command", IconName::Clock, "line history function log -L",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::ask_lines_of(repo, files, window, cx));
        }))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::Recorded]).reads().advanced();
    RESTORE_FILE = command("file.restore", "app.file.restore", IconName::ArchiveRestore,
        "restore checkout file from commit",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::restore_from(repo, files, Version::This, window, cx));
        }))
        .wants(Kind::Files).many("past.files.restore").needs(&[Need::InVersion, Need::Settled]);
    RESTORE_FILE_BEFORE = command("file.restore_before", "app.file.restore_before", IconName::ArchiveRestore,
        "restore file deleted parent",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::restore_from(repo, files, Version::Before, window, cx));
        }))
        .wants(Kind::Files).many("past.files.restore_before").needs(&[Need::BeforeVersion, Need::Settled]).advanced();
    RESTORE_FILE_INDEX = command("file.restore_index", "app.file.restore_index", IconName::ArchiveRestore,
        "restore file staged index",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::restore_staged(repo, files, window, cx));
        }))
        .wants(Kind::Files).needs(&[Need::InVersion]).advanced();
    TAKE_OUT_FILE = command("file.take_out", "fixes.file.command", IconName::Trash, "secret large file remove history",
        Run::Object(|repo, object, window, cx| with_files(object, |files| {
            let path = files.single().map(|file| file.path.clone());
            commands::take_out_file(repo, path, window, cx);
        })))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::InVersion, Need::Settled]).menu_only();
    OPEN_VERSION = command("file.open_version", "app.file.open_version", IconName::ExternalLink,
        "open old version historic file editor",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::open_version(repo, files, window, cx));
        }))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::InVersion]).reads();
    EXPORT_FILE = command("file.export", "app.file.export", IconName::Save, "export file save as",
        Run::Object(|repo, object, window, cx| {
            with_files(object, |files| commands::export_files(repo, files, window, cx));
        }))
        .wants(Kind::Files).many("past.files.export").needs(&[Need::InVersion]).reads().advanced();
    COPY_PATH = command("file.copy_path", "app.file.copy_path", IconName::Copy, "copy path",
        Run::Object(|_, object, window, cx| with_files(object, |files| {
            let paths: Vec<&str> = files.files.iter().map(|file| file.path.as_str()).collect();
            copy(paths.join("\n"), window, cx);
        })))
        .wants(Kind::Files).reads();
    COPY_FULL_PATH = command("file.copy_full_path", "app.file.copy_full_path", IconName::Copy,
        "copy absolute full path",
        Run::Object(|repo, object, window, cx| with_files(object, |files| {
            let root = repo.read(cx).path();
            // Git's paths always use "/", which Windows does not show anywhere
            let full = |file: &FileChange| file.path.split('/').fold(root.to_owned(), |path, part| path.join(part));
            let paths: Vec<String> = files.files.iter().map(|file| full(file).display().to_string()).collect();
            copy(paths.join("\n"), window, cx);
        })))
        .wants(Kind::Files).reads();
    OPEN_FILE = command("file.open", "app.file.open", IconName::ExternalLink, "open default app editor",
        Run::Object(|repo, object, _, cx| with_files(object, |files| {
            let root = repo.read(cx).path();
            files.files.iter().for_each(|file| cx.open_with_system(&root.join(&file.path)));
        })))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::OnDisk]).meanwhile();
    EDIT_OUTSIDE = command("file.edit", "desktop.tools.edit_file", IconName::ExternalLink, "external editor open ide",
        Run::Object(|repo, object, window, cx| with_files(object, |files| {
            commands::open_files_with(repo, files, window, cx);
        })))
        .wants(Kind::Files).named(EDIT_IN).needs(&[Need::OneFile, Need::OnDisk]).reads();
    EXTERNAL_DIFF = command("file.external_diff", "desktop.tools.external_diff", IconName::Columns2,
        "external difftool compare",
        Run::Object(|repo, object, window, cx| with_files(object, |files| {
            commands::compare_with_tool(repo, files, window, cx);
        })))
        .wants(Kind::Files).needs(&[Need::OneFile]).reads().advanced();
    REVEAL_FILE = command("file.reveal", "app.file.reveal", IconName::FolderOpen, "reveal finder explorer folder",
        Run::Object(|repo, object, _, cx| with_files(object, |files| {
            if let Some(file) = files.files.first() {
                cx.reveal_path(&repo.read(cx).path().join(&file.path));
            }
        })))
        .wants(Kind::Files).needs(&[Need::OneFile, Need::OnDisk]).meanwhile();

    // ---- A repository in the recent list or in a tab ----
    OPEN_PROJECT = command("project.open", "app.project.open", IconName::FolderOpen, "open recent",
        Run::Tabs(|_, object, window, cx| commands::open_projects(object.projects().to_vec(), window, cx)))
        .many("desktop.home.open_many").reads().menu_only();
    PROJECT_TERMINAL = command("project.terminal", "desktop.terminal.open_project", IconName::SquareTerminal,
        "open terminal shell project",
        Run::Tabs(|_, object, window, cx| commands::open_as_terminals(object.projects().to_vec(), window, cx)))
        .many("desktop.terminal.open_projects").reads();
    OPEN_TERMINAL = command("repository.open_terminal", "desktop.tools.open_terminal", IconName::ExternalLink,
        "external system terminal shell iterm warp ghostty",
        Run::Tabs(|_, object, window, cx| {
            commands::open_terminal_program(object.projects().to_vec(), window, cx);
        }))
        .many("desktop.tools.open_terminals")
        .on(|| Box::new(OpenTerminal)).keys(&["secondary-shift-e"]).reads();
    REVEAL_PROJECT = command("project.reveal", "app.project.reveal", IconName::FolderOpen, "reveal finder explorer",
        Run::Tabs(|_, object, _, cx| {
            if let Object::Project(path) = object {
                cx.reveal_path(path);
            }
        }))
        .reads();
    COPY_PROJECT_PATH = command("project.copy_path", "app.project.copy_path", IconName::Copy, "copy repository path",
        Run::Tabs(|_, object, window, cx| {
            let paths: Vec<String> = object.projects().iter().map(|path| path.display().to_string()).collect();
            copy(paths.join("\n"), window, cx);
        }))
        .many("desktop.home.copy_paths").reads();
    CLOSE_PROJECT = command("tab.close_this", "app.command.close_tab", IconName::Close, "close tab",
        Run::Tabs(|shell, object, window, cx| {
            if let Object::Project(path) = object {
                shell.close_path(path, window, cx);
            }
        }))
        .needs(&[Need::Unpinned]).reads().menu_only();
    MOVE_TAB_LEFT = command("tab.move_left", "app.command.move_tab_left", IconName::ArrowLeft, "move tab left reorder",
        Run::Tabs(|shell, object, window, cx| {
            if let Object::Project(path) = object {
                shell.shift_tab(path, false, window, cx);
            }
        }))
        .needs(&[Need::Tab, Need::RoomBefore]).keys(&["ctrl-shift-pageup"]).reads();
    MOVE_TAB_RIGHT = command("tab.move_right", "app.command.move_tab_right", IconName::ArrowRight,
        "move tab right reorder",
        Run::Tabs(|shell, object, window, cx| {
            if let Object::Project(path) = object {
                shell.shift_tab(path, true, window, cx);
            }
        }))
        .needs(&[Need::Tab, Need::RoomAfter]).keys(&["ctrl-shift-pagedown"]).reads();
    PIN_TAB = command("tab.pin", "app.command.pin_tab", IconName::Pin, "pin unpin tab",
        Run::Tabs(|shell, object, window, cx| {
            if let Object::Project(path) = object {
                shell.toggle_pin(path, window, cx);
            }
        }))
        .needs(&[Need::Tab]).reads();
    CLOSE_OTHERS = command("tab.close_others", "app.command.close_other_tabs", IconName::Close, "close other tabs",
        Run::Tabs(|shell, object, window, cx| {
            if let Object::Project(path) = object {
                shell.close_others(path, window, cx);
            }
        }))
        .needs(&[Need::Tab, Need::OtherTabs, Need::UnpinnedOthers]).reads();
    OPEN_IN_NEW_WINDOW = command("project.open_in_new_window", "app.project.open_in_new_window", IconName::AppWindow,
        "open new window",
        Run::Tabs(|_, object, window, cx| {
            commands::open_in_windows(object.projects().to_vec(), window, cx);
        }))
        .many("desktop.home.open_many_windows").reads().menu_only();
    MOVE_TO_NEW_WINDOW = command("tab.move_to_new_window", "app.command.move_to_new_window", IconName::AppWindow,
        "move tab new window detach",
        Run::Tabs(|shell, object, window, cx| {
            if let Object::Project(path) = object {
                shell.move_path(path, Destination::New(None), window, cx);
            }
        }))
        .needs(&[Need::Tab, Need::OtherTabs]).reads();
    MOVE_TO_WINDOW = command("tab.move_to_window", "app.command.move_to_window", IconName::AppWindow,
        "move tab other window merge",
        Run::Tabs(|shell, object, window, cx| {
            if let Object::Project(path) = object {
                shell.choose_window_for(path, window, cx);
            }
        }))
        .needs(&[Need::Tab, Need::OtherWindows]).reads();
    FORGET_PROJECT = command("project.forget", "app.home.forget", IconName::Close, "forget recent",
        Run::Tabs(|_, object, window, cx| commands::forget_projects(object.projects().to_vec(), window, cx)))
        .on(|| Box::new(ForgetProjects)).keys(&["secondary-backspace"]).keys_in_lists()
        .many("desktop.home.forget_many").reads().menu_only();
    UPDATE_PROJECT = command("project.update", "desktop.home.update", IconName::ArrowDownToLine,
        "pull fast-forward ff-only",
        Run::Tabs(|shell, object, window, cx| {
            let paths = object.projects().to_vec();
            shell.home().update(cx, |home, cx| home.update_these(paths, window, cx));
        }))
        .many("desktop.home.update_many").menu_only();

    FAVORITE_PROJECT = command("project.favorite", "desktop.home.favorite", IconName::Star, "favorite star pin",
        Run::Tabs(|_, object, window, cx| commands::toggle_favorites(object.projects(), window, cx)))
        .on(|| Box::new(FavoriteProjects)).keys(&["secondary-b"]).keys_in_lists()
        .many("desktop.home.favorite").reads();
    DESCRIBE_PROJECT = command("project.describe", "desktop.home.describe", IconName::Pencil, "alias note rename",
        Run::Tabs(|_, object, window, cx| {
            if let Object::Project(path) = object {
                commands::describe_project(path.clone(), window, cx);
            }
        }))
        .reads();
    GROUP_PROJECT = command("project.group", "desktop.home.move_to_group", IconName::FolderTree, "group folder",
        Run::Tabs(|_, object, window, cx| {
            commands::group_projects(object.projects().to_vec(), window, cx);
        }))
        .many("desktop.home.move_to_group").reads();
    RAISE_PROJECT = command("project.move_up", "desktop.home.move_up", IconName::ArrowUp, "move up order",
        Run::Tabs(|_, object, _, cx| {
            if let Object::Project(path) = object {
                commands::arrange(cx, |library| library.step(path, true));
            }
        }))
        .reads().menu_only();
    LOWER_PROJECT = command("project.move_down", "desktop.home.move_down", IconName::ArrowDown, "move down order",
        Run::Tabs(|_, object, _, cx| {
            if let Object::Project(path) = object {
                commands::arrange(cx, |library| library.step(path, false));
            }
        }))
        .reads().menu_only();

    // ---- The application ----
    SCAN_FOLDER = command("app.scan", "desktop.home.scan", IconName::FolderSearch, "scan find repositories folder",
        Run::App(Shell::scan_folder))
        .reads();
    RECAP = command("app.recap", "recap.command", IconName::ClipboardList,
        "recap report standup daily weekly today yesterday week",
        Run::App(Shell::show_recap))
        .reads();
    IMPORT_SOURCETREE = command("app.import_sourcetree", "import.command", IconName::FolderTree,
        "sourcetree import bookmarks accounts migrate atlassian",
        Run::App(Shell::import_sourcetree))
        .reads();
    NEW_GROUP = command("app.new_group", "desktop.home.new_group", IconName::FolderPlus, "group new",
        Run::App(|_, window, cx| commands::create_group(Vec::new(), window, cx)))
        .reads();
    UPDATE_PROJECTS = command("app.update_projects", "desktop.home.update_all", IconName::ArrowDownToLine,
        "pull all fast-forward ff-only",
        Run::App(Shell::update_projects))
        .reads();
    OPEN = command("app.open", "app.command.open", IconName::FolderOpen, "open repository",
        Run::App(Shell::choose_repository))
        .on(|| Box::new(OpenRepository)).keys(&["secondary-o", "secondary-t"]).reads();
    SHOW_PROJECTS = command("app.projects", "app.command.projects", IconName::FolderGit2,
        "projects repositories home browser switch",
        Run::App(Shell::show_projects))
        .on(|| Box::new(ShowProjects)).keys(&["secondary-0"]).reads();
    CLONE = command("app.clone", "app.command.clone", IconName::CloudDownload, "clone",
        Run::App(Shell::clone_repository))
        .on(|| Box::new(CloneRepository)).reads();
    CREATE = command("app.create", "app.command.create", IconName::FolderPlus, "init new repository",
        Run::App(Shell::create))
        .on(|| Box::new(CreateRepository)).reads();
    CLOSE_TAB = command("tab.close", "app.command.close_tab", IconName::Close, "close tab",
        Run::App(Shell::close_active))
        .on(|| Box::new(CloseTab)).keys(&["secondary-w"]).reads();
    REOPEN_TAB = command("tab.reopen", "app.command.reopen_tab", IconName::ArchiveRestore, "reopen closed tab",
        Run::App(Shell::reopen_tab))
        .on(|| Box::new(ReopenTab)).keys(&["secondary-shift-t"]).needs(&[Need::ClosedTab]).reads();
    CLOSE_WINDOW = command("window.close", "app.command.close_window", IconName::Close, "close window",
        Run::App(|shell, _, cx| shell.close_window(cx)))
        .on(|| Box::new(CloseWindow)).keys(&["secondary-shift-w"]).reads();
    // Menus show the first key. An arrow there would let the macOS menu take it from text, where it moves the cursor
    NEXT_TAB = command("tab.next", "app.command.next_tab", IconName::ArrowRight, "next tab",
        Run::App(|shell, window, cx| shell.step_tab(true, window, cx)))
        .on(|| Box::new(NextTab)).keys(&["ctrl-tab", "secondary-right"]).reads();
    PREVIOUS_TAB = command("tab.previous", "app.command.previous_tab", IconName::ArrowLeft, "previous tab",
        Run::App(|shell, window, cx| shell.step_tab(false, window, cx)))
        .on(|| Box::new(PreviousTab)).keys(&["ctrl-shift-tab", "secondary-left"]).reads();
    PALETTE = command("app.palette", "app.command.palette", IconName::Search, "command palette",
        Run::App(Shell::open_palette))
        .on(|| Box::new(CommandPalette)).keys(&["secondary-k"]).reads();
    SETTINGS = command("app.settings", "app.command.settings", IconName::Settings, "settings preferences",
        Run::App(|_, window, cx| settings_dialog::open(settings_dialog::Section::General, window, cx)))
        .on(|| Box::new(OpenSettings)).keys(&["secondary-,"]).reads();
    ACCOUNTS = command("app.accounts", "hosting.command.connections", IconName::Globe,
        "accounts sign in login token ssh key proxy network",
        // The dialog looks at the window, which is in use right now
        Run::App(|_, window, cx| {
            window.defer(cx, |window, cx| connections::open(Section::Accounts, window, cx));
        }))
        .reads();
    SHORTCUTS = command("app.shortcuts", "app.command.shortcuts", IconName::Command, "keyboard shortcuts keymap",
        Run::App(|_, window, cx| shortcuts::open(window, cx)))
        .on(|| Box::new(ShowShortcuts)).keys(&["secondary-/"]).reads();
    TOGGLE_MODE = command("app.toggle_mode", "app.command.toggle_mode", IconName::LayoutDashboard,
        "simple professional mode",
        Run::App(|_, _, cx| update_settings(cx, |settings| settings.simple = !settings.simple)))
        .on(|| Box::new(ToggleMode)).reads();
    TOGGLE_APPEARANCE = command("app.toggle_appearance", "app.command.toggle_appearance", IconName::Palette,
        "theme dark light",
        Run::App(|_, _, cx| crate::themes::toggle_appearance(cx)))
        .on(|| Box::new(ToggleAppearance)).reads();

    SPLIT_DIFF = command("view.split_diff", "app.command.split_diff", IconName::Columns2, "split unified diff",
        Run::App(|_, _, cx| update_settings(cx, |settings| settings.split_diff ^= true)))
        .checked(|settings| settings.split_diff).reads();
    WRAP_DIFF = command("view.wrap_diff", "app.command.wrap_diff", IconName::TextWrap, "wrap lines diff",
        Run::App(|_, _, cx| update_settings(cx, |settings| settings.wrap_diff ^= true)))
        .checked(|settings| settings.wrap_diff).reads();
    FORGET_ALL = command("project.forget_all", "app.command.forget_all", IconName::Close, "clear recent",
        Run::App(|_, _, cx| update_settings(cx, |settings| settings.recent.clear())))
        .needs(&[Need::Recent]).reads();
    NEW_WINDOW = command("window.new", "app.command.new_window", IconName::AppWindow, "new window",
        Run::App(|_, _, cx| windows::open_new(cx, |_, _, _| {})))
        .on(|| Box::new(NewWindow)).keys(&["secondary-shift-n"]).reads();
    GO_TO_WINDOW = command("window.go_to", "app.command.go_to_window", IconName::AppWindow, "switch window list",
        Run::App(Shell::go_to_window))
        .needs(&[Need::OtherWindows]).reads();
    MINIMIZE = command("window.minimize", "app.command.minimize", IconName::Minus, "minimize window",
        Run::App(|_, window, _| window.minimize_window()))
        .reads();
    FULL_SCREEN = command("window.full_screen", "app.command.full_screen", IconName::Maximize, "full screen",
        Run::App(|_, window, _| window.toggle_fullscreen()))
        .reads();
    MENU_BAR = command("app.menu_bar", "app.command.menu_bar", IconName::Menu, "menu bar",
        Run::App(Shell::open_menu_bar))
        .keys(&["f10"]).reads();
    EDIT_ACTIONS = command("app.actions", "desktop.custom.edit", IconName::Command, "custom actions scripts own",
        Run::App(|shell, window, cx| {
            let repo = shell.workspace().map(|workspace| workspace.read(cx).state.clone());
            custom_actions::open(repo, window, cx);
        }))
        .reads();
    CRASH_REPORTS = command("app.crash_reports", "desktop.crash.title", IconName::TriangleAlert,
        "crash report log panic",
        Run::App(|_, window, cx| crash_reports::open(window, cx)))
        .reads();
    DIAGNOSTICS = command("app.diagnostics", "desktop.diagnostics.command", IconName::Bug,
        "diagnostics package support report issue bug debug log export",
        Run::App(|_, window, cx| diagnostics::open(window, cx)))
        .reads();
    CHECK_UPDATES = command("app.check_updates", "update.command", IconName::CloudDownload,
        "update upgrade new version download",
        Run::App(|_, window, cx| updates::open(window, cx)))
        .reads();
    GUIDE = command("app.guide", "guide.title", IconName::BookOpen,
        "guide tour tutorial help getting started introduction",
        Run::App(|_, window, cx| guide::open(window, cx)))
        .reads();
    ABOUT = command("app.about", "app.command.about", IconName::Info, "about version",
        Run::App(|_, window, cx| about::open(window, cx)))
        .reads();
    QUIT = command("app.quit", "app.command.quit", IconName::Close, "quit exit",
        Run::App(|_, _, cx| closing::request(closing::What::App, cx)))
        .on(|| Box::new(Quit)).keys(&["secondary-q"]).reads();

    // ---- Lists ----
    LIST_NEXT = command("list.next", "app.command.list_next", IconName::ArrowDown, "", Run::List)
        .on(|| Box::new(SelectNext)).keys(&["j", "down"]).reads();
    LIST_PREVIOUS = command("list.previous", "app.command.list_previous", IconName::ArrowUp, "", Run::List)
        .on(|| Box::new(SelectPrevious)).keys(&["k", "up"]).reads();
    // What each system uses to get to the ends of a list comes first. Laptops lack Home and End, but not every keyboard
    LIST_FIRST = command("list.first", "app.command.list_first", IconName::ArrowUp, "top home", Run::List)
        .on(|| Box::new(SelectFirst)).keys_by_system(&["secondary-up", "home"], &["home", "secondary-home"]).reads();
    LIST_LAST = command("list.last", "app.command.list_last", IconName::ArrowDown, "bottom end", Run::List)
        .on(|| Box::new(SelectLast)).keys_by_system(&["secondary-down", "end"], &["end", "secondary-end"]).reads();
    LIST_EXTEND_NEXT = command("list.extend_next", "app.command.list_extend_next", IconName::ArrowDown, "",
        Run::List)
        .on(|| Box::new(ExtendNext)).keys(&["shift-j", "shift-down"]).reads();
    LIST_EXTEND_PREVIOUS = command("list.extend_previous", "app.command.list_extend_previous", IconName::ArrowUp,
        "", Run::List)
        .on(|| Box::new(ExtendPrevious)).keys(&["shift-k", "shift-up"]).reads();
    LIST_EXTEND_FIRST = command("list.extend_first", "app.command.list_extend_first", IconName::ArrowUp, "",
        Run::List)
        .on(|| Box::new(ExtendFirst))
        .keys_by_system(&["secondary-shift-up", "shift-home"], &["shift-home", "secondary-shift-home"]).reads();
    LIST_EXTEND_LAST = command("list.extend_last", "app.command.list_extend_last", IconName::ArrowDown, "",
        Run::List)
        .on(|| Box::new(ExtendLast))
        .keys_by_system(&["secondary-shift-down", "shift-end"], &["shift-end", "secondary-shift-end"]).reads();
    LIST_SELECT_ALL = command("list.select_all", "desktop.list.select_all", IconName::Check, "", Run::List)
        .on(|| Box::new(SelectAllRows)).keys(&["secondary-a"]).reads();
    LIST_INVERT = command("list.invert", "desktop.list.invert", IconName::Check, "", Run::List)
        .on(|| Box::new(InvertSelection)).keys(&["secondary-shift-i"]).reads();
    LIST_MOVE_UP = command("list.move_up", "app.command.list_move_up", IconName::ArrowUp, "", Run::List)
        .on(|| Box::new(MoveItemUp)).keys(&["alt-up"]).reads();
    LIST_MOVE_DOWN = command("list.move_down", "app.command.list_move_down", IconName::ArrowDown, "", Run::List)
        .on(|| Box::new(MoveItemDown)).keys(&["alt-down"]).reads();
    LIST_TOGGLE = command("list.toggle", "app.command.list_toggle", IconName::Check, "", Run::List)
        .on(|| Box::new(ToggleStage));
    LIST_STAGE = command("list.stage", "app.command.list_stage", IconName::Plus, "", Run::List)
        .on(|| Box::new(StageSelected)).keys(&["s"]);
    LIST_UNSTAGE = command("list.unstage", "app.command.list_unstage", IconName::Minus, "", Run::List)
        .on(|| Box::new(UnstageSelected)).keys(&["shift-s"]);
    LIST_OPEN = command("list.open", "app.command.list_open", IconName::ArrowRight, "", Run::List)
        .on(|| Box::new(Activate)).keys(&["enter"]).reads();
}

/// Commands with an icon in menus.
const PICTURED: &[&Command] = &[
    &COMMIT_BRANCH,
    &COMMIT_TAG,
    &COMMIT_WORKTREE,
    &REF_BRANCH,
    &REF_TAG,
    &REF_WORKTREE,
    &PREVIEW_COMMIT,
    &PREVIEW_REF,
    &PREVIEW_STASH,
    &PREVIEW_FILES,
    &BROWSE_COMMIT,
    &BROWSE_REF,
    &COMPARE_COMMIT_HEAD,
    &COMPARE_REF_HEAD,
    &COMPARE_COMMIT_FOLDER,
    &COMPARE_REF_FOLDER,
    &EXTERNAL_DIFF,
    &INTEGRATE,
    &INTEGRATE_COMMIT,
    &REBASE_ONTO,
    &REBASE_ONTO_COMMIT,
    &SWITCH_AND_REBASE,
    &ORGANIZE,
    &CHERRY_PICK,
    &REVERT,
    &PULL,
    &PUSH,
    &REFS_PULL,
    &REFS_PUSH,
    &REFS_FETCH,
    &FETCH_REMOTE,
    &PUSH_TAG,
    &FILE_HISTORY,
    &EDIT_OUTSIDE,
    &REVEAL_FILE,
    &RESTORE_FILE,
    &EXPLAIN_COMMIT,
    &EXPLAIN_FILES,
    &WEB_COMMIT,
    &WEB_REF,
    &WEB_REMOTE,
    &WEB_FILE,
    &RENAME_BRANCH,
    &DELETE_REF,
    &REFS_DELETE,
    &DROP_STASH,
    &REMOVE_REMOTE,
    &REMOVE_WORKTREE,
];

/// Names the program, which is only known while the application runs.
const EDIT_IN: &str = "desktop.tools.edit_in";

fn with_files(object: &Object, run: impl FnOnce(&Files)) {
    if let Object::Files(files) = object {
        run(files);
    }
}

/// Recent repositories with a name for menus; the folder above tells repositories of the same name apart.
pub fn project_names(settings: &Settings) -> Vec<(PathBuf, String)> {
    let names: Vec<String> = settings.recent.iter().map(RecentRepo::name).collect();
    settings
        .recent
        .iter()
        .zip(&names)
        .map(|(recent, name)| {
            let shared = names.iter().filter(|other| *other == name).count() > 1;
            let parent = recent.path.parent().filter(|_| shared);
            if let Some(alias) = settings.desktop.library.alias(&recent.path) {
                return (recent.path.clone(), alias.to_owned());
            }
            let text = match parent {
                Some(parent) => format!("{name} — {}", parent.display()),
                None => name.clone(),
            };
            (recent.path.clone(), text)
        })
        .collect()
}

/// Whether a ref can be named as something to switch to, merge and so on.
pub fn is_selectable(info: &RefInfo) -> bool {
    !(info.kind == RefKind::RemoteBranch && info.name.ends_with("/HEAD"))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use gpui_kit::AssetSource as _;

    use super::*;

    #[test]
    fn ids_are_unique_and_stable() {
        let mut seen = HashSet::new();
        for command in ALL {
            assert!(seen.insert(command.id), "duplicate id {}", command.id);
            let plain = |c: char| c.is_ascii_lowercase() || c == '_' || c == '.';
            assert!(
                command.id.contains('.') && command.id.chars().all(plain),
                "{}",
                command.id
            );
        }
    }

    #[test]
    fn names_and_aliases_exist_in_every_language() {
        for command in ALL {
            for key in command.translation_keys() {
                for language in Language::ALL {
                    let text = translate_in(language, &key, &[]);
                    assert_ne!(text, key, "{} lacks {key} in {}", command.id, language.code());
                    // Anything else would show up literally in a menu
                    let rest = ["{name}", "{count}", "{branch}", "{base}", "{editor}"]
                        .iter()
                        .fold(text, |text, known| text.replace(known, ""));
                    assert!(!rest.contains(['{', '}']), "{key}: unknown placeholder in {rest}");
                }
            }
        }
    }

    #[test]
    fn icons_are_bundled() {
        for command in ALL {
            let icon = crate::icons::AppAssets.load(&command.icon.path()).expect("load");
            assert!(icon.is_some(), "{} uses an icon that is not bundled", command.id);
        }
    }

    #[test]
    fn dangerous_commands_are_marked() {
        for command in [
            &FORCE_PUSH,
            &RESET_HARD,
            &REMOVE_REMOTE,
            &REMOVE_WORKTREE,
            &PUSH_TAG,
            &PUSH_TAGS,
        ] {
            assert_eq!(command.risk, Risk::Danger, "{}", command.id);
        }
    }
}
