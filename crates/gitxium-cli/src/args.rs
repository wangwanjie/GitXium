//! Command line definition.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use gitxium_core::{
    handover::Check,
    model::{DiffOptions, Whitespace},
};

use crate::{
    blocks::Choice,
    conflicts::Take,
    explain::ExplainCommand,
    handover,
    hosting::{AccountCommand, IssueCommand, PrCommand, SshCommand, WebTarget},
    plan,
    policy::Level,
};

#[derive(Debug, Parser)]
#[command(
    name = "gitxium",
    version,
    about = "Git with previews, undo and stable JSON output, for people and agents"
)]
pub struct Cli {
    /// Run as if started in this directory.
    #[arg(short = 'C', long = "directory", global = true, value_name = "PATH")]
    pub directory: Option<PathBuf>,
    /// Print `{ok, data | error}` JSON on standard output.
    #[arg(long, global = true)]
    pub json: bool,
    /// Show what a change would affect without doing it.
    #[arg(long, global = true)]
    pub dry_run: bool,
    /// Confirm operations that affect a remote or cannot be fully undone.
    #[arg(short, long, global = true)]
    pub yes: bool,
    /// Carry out exactly the change a --dry-run showed; refused when anything it was based on changed.
    #[arg(long, global = true, value_name = "ID", conflicts_with = "dry_run")]
    pub plan: Option<String>,
    /// Your own ID for this change. Repeating it returns the first result instead of doing the work again.
    #[arg(long, global = true, value_name = "ID")]
    pub request_id: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}

/// Paths, or an explicit request for everything.
#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub struct Paths {
    pub paths: Vec<String>,
    /// Every changed file.
    #[arg(short = 'A', long)]
    pub all: bool,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Branch, staged, unstaged and conflicted files.
    Status(Paging),
    /// Commit history of HEAD.
    Log {
        revisions: Vec<String>,
        /// Only history touching this path.
        #[arg(long)]
        path: Option<String>,
        /// All branches and tags.
        #[arg(long)]
        all: bool,
        #[arg(long)]
        first_parent: bool,
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        skip: usize,
        /// Continue after a previous page, instead of --skip.
        #[arg(long, conflicts_with = "skip")]
        cursor: Option<String>,
    },
    /// Find commits: words, "phrases", author: after: before: path: branch: content: regex: is:merge no:merge.
    /// `author:me` is you; dates are 2026-12-24, today or 7d, 2w, 3m, 1y ago.
    Search {
        /// One argument, such as 'crash author:"Ada Lovelace" after:2w'.
        query: String,
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: usize,
        /// Print the `git log` command for this search instead of running it.
        #[arg(long)]
        print_command: bool,
    },
    /// Commits that changed some lines or one function of a file.
    Lines {
        path: String,
        /// `start,end`, one-based and inclusive.
        #[arg(
            short = 'L',
            long,
            value_name = "START,END",
            required_unless_present = "function"
        )]
        lines: Option<String>,
        /// The first function whose heading contains this text.
        #[arg(long, conflicts_with = "lines")]
        function: Option<String>,
        /// Version the line numbers belong to; the file on disk by default.
        #[arg(long)]
        revision: Option<String>,
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: usize,
    },
    /// Branches and tags that contain a commit.
    Contains {
        #[arg(default_value = "HEAD")]
        revision: String,
    },
    /// Where HEAD or a branch has been, newest first.
    Reflog {
        /// `HEAD`, or a full name such as refs/heads/main.
        #[arg(default_value = "HEAD")]
        name: String,
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: usize,
    },
    /// Save the files of a version as .zip, .tar.gz or .tar, outside the repository.
    Archive {
        revision: String,
        /// The file to write; one that exists is replaced.
        output: PathBuf,
        /// Put everything into this folder within the archive.
        #[arg(long)]
        folder: Option<String>,
    },
    /// One commit and its files.
    Show {
        #[arg(default_value = "HEAD")]
        revision: String,
        /// Include the diff.
        #[arg(short, long, conflicts_with_all = ["limit", "cursor"])]
        patch: bool,
        #[command(flatten)]
        paging: Paging,
    },
    /// Changes; unstaged by default.
    Diff {
        paths: Vec<String>,
        /// HEAD to index.
        #[arg(long)]
        staged: bool,
        /// HEAD to worktree.
        #[arg(long)]
        worktree: bool,
        #[arg(long, value_name = "REVISION")]
        commit: Option<String>,
        /// `A..B` or `A...B`.
        #[arg(long)]
        range: Option<String>,
        /// Only list files and line counts.
        #[arg(long)]
        stat: bool,
        #[arg(short = 'U', long, default_value_t = 3)]
        context: u32,
        #[arg(short = 'w', long)]
        ignore_whitespace: bool,
        /// Which differences in whitespace count.
        #[arg(
            long,
            value_enum,
            value_name = "MODE",
            conflicts_with = "ignore_whitespace",
            default_value = "exact"
        )]
        whitespace: WhitespaceMode,
        /// Return one page of about this many patch lines, default 400.
        #[arg(long, value_name = "N", conflicts_with = "stat")]
        max_lines: Option<usize>,
        /// With --stat: files per page, at most 200.
        #[arg(long, value_name = "N", requires = "stat")]
        limit: Option<usize>,
        /// Continue after a previous page.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Compare any two files or folders, also outside of a repository.
    CompareFiles(CompareArgs),
    /// Merge in the desktop app and wait for it, as `git mergetool` expects. Fails unless the result was saved without
    /// open conflicts.
    Mergetool {
        /// The common ancestor; may be missing when both sides added the file.
        base: PathBuf,
        local: PathBuf,
        remote: PathBuf,
        /// The file that gets the result.
        merged: PathBuf,
    },
    /// Compare in the desktop app and wait for it, as `git difftool` expects.
    Difftool { local: PathBuf, remote: PathBuf },
    /// Show the settings that make Git use both commands above; writes them only with --yes.
    ToolSetup,
    /// Who last changed each line.
    Blame {
        path: String,
        #[arg(long)]
        revision: Option<String>,
        /// `start,end`, one-based and inclusive.
        #[arg(short = 'L', long, value_name = "START,END")]
        lines: Option<String>,
    },
    /// Stage files, or chosen blocks or lines of one file.
    Stage {
        #[command(flatten)]
        paths: Paths,
        #[command(flatten)]
        choice: Choose,
    },
    /// Remove files, or chosen blocks or lines of one file, from the index.
    Unstage {
        #[command(flatten)]
        paths: Paths,
        #[command(flatten)]
        choice: Choose,
    },
    /// Blocks and lines of one changed file, with the numbers `stage` and `unstage` take.
    Blocks {
        path: String,
        /// Staged changes instead of unstaged ones.
        #[arg(long)]
        staged: bool,
        /// Continue after a previous page.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Compare two commits, branches or tags, or one with uncommitted work.
    Compare {
        from: String,
        /// Without it, the files on disk.
        to: Option<String>,
        /// Compare with what is staged.
        #[arg(long, conflicts_with = "to")]
        staged: bool,
        /// Only what the second side changed since both split.
        #[arg(long)]
        since_split: bool,
        /// Which of several common ancestors counts.
        #[arg(long, value_name = "REVISION", requires = "since_split")]
        base: Option<String>,
        /// Limit to this file or folder; repeatable.
        #[arg(long = "path", value_name = "PATH")]
        paths: Vec<String>,
        /// Patches instead of the list of files.
        #[arg(short, long)]
        patch: bool,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Bring back one file as it was in a version.
    RestoreFile {
        path: String,
        #[arg(long, value_name = "REVISION")]
        from: String,
        /// Change what is staged instead of the file on disk.
        #[arg(long)]
        staged: bool,
    },
    /// Copy commits onto the current branch.
    CherryPick(Replay),
    /// Add commits that take other commits back.
    Revert(Replay),
    /// Create a tag; `branch` lists them.
    Tag {
        name: String,
        #[arg(default_value = "HEAD")]
        target: String,
        /// Makes an annotated tag.
        #[arg(short, long)]
        message: Option<String>,
    },
    /// List the commits after a base, or rewrite them from a list of steps.
    Rewrite {
        /// The last commit that stays as it is.
        base: String,
        /// JSON list of `{"action": "pick|reword|squash|fixup|drop", "commit": ID, "message": TEXT}`, oldest
        /// first, with every commit; `-` reads standard input.
        #[arg(long, value_name = "FILE", conflicts_with = "cursor")]
        steps: Option<PathBuf>,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Throw away unstaged changes (restorable with undo).
    Discard(Paths),
    /// Commit staged changes after checking them for secrets.
    Commit {
        #[arg(short, long)]
        message: Vec<String>,
        #[arg(long)]
        amend: bool,
        #[arg(long)]
        allow_empty: bool,
        #[arg(short, long)]
        signoff: bool,
        /// Skip repository hooks.
        #[arg(long)]
        no_verify: bool,
        /// Record someone else as the author: "Name <name@example.com>".
        #[arg(long, value_name = "AUTHOR")]
        author: Option<String>,
        /// Do not sign the commit, whatever the settings say.
        #[arg(long)]
        no_sign: bool,
        /// Commit even though the secret check reported findings.
        #[arg(long)]
        allow_secrets: bool,
        /// Commit only these paths as they are on disk; other staged files stay staged.
        #[arg(value_name = "PATH")]
        paths: Vec<String>,
        /// Commit the staged files together with the paths.
        #[arg(short, long, requires = "paths")]
        include: bool,
    },
    /// List or manage branches.
    Branch {
        #[command(subcommand)]
        command: Option<BranchCommand>,
    },
    /// Switch to a branch.
    Switch {
        name: String,
        /// Check out a commit without a branch.
        #[arg(long)]
        detach: bool,
    },
    /// Download from remotes.
    /// Without a name every remote is fetched.
    Fetch {
        remote: Option<String>,
        /// Keep the local record of branches that were deleted on the remote.
        #[arg(long)]
        no_prune: bool,
        /// Also fetch tags on commits no fetched branch contains.
        #[arg(long, conflicts_with = "no_tags")]
        tags: bool,
        #[arg(long)]
        no_tags: bool,
    },
    /// Fetch and integrate the current branch; fast-forward only by default.
    Pull {
        #[arg(long, conflicts_with = "rebase")]
        merge: bool,
        #[arg(long)]
        rebase: bool,
        /// Merge and always record a merge commit.
        #[arg(long, conflicts_with_all = ["merge", "rebase"])]
        no_ff: bool,
        /// Put uncommitted changes aside and bring them back afterwards.
        #[arg(long)]
        autostash: bool,
    },
    /// Send commits to a remote; needs --yes.
    Push {
        remote: Option<String>,
        branch: Option<String>,
        /// Force with lease.
        #[arg(short, long)]
        force: bool,
        /// Send every tag along with the branch.
        #[arg(long)]
        tags: bool,
        /// Send every tag and no branch.
        #[arg(long, conflicts_with_all = ["branch", "force", "tags"])]
        tags_only: bool,
        /// Send this one tag and nothing else.
        #[arg(long, value_name = "NAME", conflicts_with_all = ["branch", "force", "tags", "tags_only"])]
        tag: Option<String>,
    },
    /// Merge into the current branch.
    Merge {
        #[arg(required_unless_present_any = ["continue_", "abort"])]
        revision: Option<String>,
        #[arg(long, group = "mode")]
        ff_only: bool,
        #[arg(long, group = "mode")]
        no_ff: bool,
        #[arg(long, group = "mode")]
        squash: bool,
        #[arg(long = "continue", conflicts_with_all = ["revision", "abort", "mode"])]
        continue_: bool,
        #[arg(long, conflicts_with_all = ["revision", "mode"])]
        abort: bool,
    },
    /// Rebase the current branch.
    Rebase {
        #[arg(required_unless_present_any = ["continue_", "skip", "abort"])]
        onto: Option<String>,
        /// Put uncommitted changes aside and bring them back at the end.
        #[arg(long, requires = "onto")]
        autostash: bool,
        /// Make merges again instead of putting all commits in one line.
        #[arg(long, requires = "onto")]
        keep_merges: bool,
        #[arg(long = "continue", conflicts_with_all = ["onto", "skip", "abort"])]
        continue_: bool,
        #[arg(long, conflicts_with_all = ["onto", "abort"])]
        skip: bool,
        #[arg(long, conflicts_with = "onto")]
        abort: bool,
    },
    /// List or manage stashes.
    Stash {
        #[command(subcommand)]
        command: Option<StashCommand>,
    },
    /// List or manage worktrees.
    Worktree {
        #[command(subcommand)]
        command: Option<WorktreeCommand>,
    },
    /// Submodules with the recorded and the checked out commit.
    Submodules,
    /// Git LFS rules, files and what is missing here. Works without git-lfs and never contacts a server.
    Lfs,
    /// Branches that are merged or whose remote branch is gone, and which of them must stay.
    MergedBranches,
    /// List conflicted files, or show both sides of one.
    Conflicts { path: Option<String> },
    /// Resolve one conflicted file.
    Resolve {
        path: String,
        #[command(flatten)]
        with: ResolveWith,
        /// The version `conflicts <path>` reported; refused when the file changed since.
        #[arg(long)]
        version: Option<String>,
    },
    /// Save the whole current state so it can be restored later.
    Checkpoint { name: String },
    /// Tasks in other folders and branches, and notes about them.
    Handover {
        #[command(subcommand)]
        command: Option<HandoverCommand>,
    },
    /// Recent operations, newest first.
    Journal {
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: usize,
        /// Restore the state saved by this entry.
        #[arg(long, value_name = "ID", conflicts_with = "cursor")]
        restore: Option<String>,
        /// Continue after a previous page.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Undo the latest operation.
    Undo,
    /// Redo the latest undo.
    Redo,
    /// Check staged content for secrets, large files and build output.
    Check {
        /// Also report blanks at the end of lines and the like, by the rules of core.whitespace.
        #[arg(long)]
        whitespace: bool,
        /// Also report new TODO, FIXME, XXX and HACK notes.
        #[arg(long)]
        todos: bool,
    },
    /// Pull requests of the project on its hosting platform.
    Pr {
        /// The remote it is on; that of the current branch by default.
        #[arg(long)]
        remote: Option<String>,
        #[command(subcommand)]
        command: PrCommand,
    },
    /// Issues of the project on its hosting platform.
    Issue {
        /// The remote it is on; that of the current branch by default.
        #[arg(long)]
        remote: Option<String>,
        #[command(subcommand)]
        command: IssueCommand,
    },
    /// Print the web address of the project, a commit, a branch or a file.
    Web(WebTarget),
    /// Accounts on hosting platforms.
    Account {
        #[command(subcommand)]
        command: AccountCommand,
    },
    /// SSH keys of the user.
    Ssh {
        #[command(subcommand)]
        command: SshCommand,
    },
    /// Show or change the proxy of one remote.
    Proxy {
        remote: String,
        /// An address, `direct` for none, or `inherit` for the general setting.
        value: Option<String>,
    },
    /// Explain something with the AI provider chosen in the desktop app; needs --yes.
    Explain {
        #[command(subcommand)]
        command: ExplainCommand,
    },
    /// Remarks the user made on diffs in this folder.
    Annotations,
    /// Serve the Model Context Protocol on standard input and output.
    Mcp(McpOptions),
    /// What this version offers to agents, and its limits.
    Capabilities,
    /// Open the desktop app.
    Open { path: Option<PathBuf> },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum WhitespaceMode {
    /// Every difference counts.
    Exact,
    /// Not at the end of a line.
    LineEnd,
    /// Not more or fewer spaces where there already are some.
    Amount,
    /// No whitespace at all.
    All,
}

impl From<WhitespaceMode> for Whitespace {
    fn from(mode: WhitespaceMode) -> Self {
        match mode {
            WhitespaceMode::Exact => Self::Exact,
            WhitespaceMode::LineEnd => Self::AtLineEnd,
            WhitespaceMode::Amount => Self::Amount,
            WhitespaceMode::All => Self::All,
        }
    }
}

#[derive(Debug, Args)]
pub struct CompareArgs {
    /// File or folder; `-` reads text from standard input.
    pub old: PathBuf,
    pub new: PathBuf,
    /// Only list files and line counts.
    #[arg(long)]
    pub stat: bool,
    #[arg(short = 'U', long, default_value_t = 3)]
    pub context: u32,
    /// Which differences in whitespace count.
    #[arg(long, value_enum, value_name = "MODE", default_value = "exact")]
    pub whitespace: WhitespaceMode,
    /// Read both sides in this encoding, such as `gbk`, instead of recognizing it.
    #[arg(long, value_name = "NAME")]
    pub encoding: Option<String>,
    /// Show the comparison in the desktop app.
    #[arg(long, conflicts_with_all = ["stat", "context", "whitespace", "encoding"])]
    pub app: bool,
}

impl CompareArgs {
    pub fn options(&self) -> DiffOptions {
        DiffOptions {
            context: self.context,
            whitespace: self.whitespace.into(),
            ..DiffOptions::default()
        }
    }
}

/// Fixed when the server starts; a client cannot change them.
#[derive(Debug, Args)]
pub struct McpOptions {
    /// Also allow repositories below this directory; repeatable.
    #[arg(long = "allow-dir", value_name = "DIR")]
    pub allow: Vec<PathBuf>,
    /// The most the server may change.
    #[arg(long, value_enum, default_value_t = Level::RemoteWrites)]
    pub policy: Level,
    /// Let a person approve dangerous operations through the client; without a way to ask, refuse them.
    #[arg(long)]
    pub strict: bool,
    /// Enable only these writing tools; repeatable.
    #[arg(long = "allow-tool", value_name = "NAME")]
    pub tools: Vec<String>,
    /// Refuse everything that would move this branch, here or on a remote; repeatable.
    #[arg(long = "protect-branch", value_name = "NAME")]
    pub protected: Vec<String>,
    /// Only read repositories below this directory; repeatable.
    #[arg(long = "read-only-dir", value_name = "DIR")]
    pub read_only: Vec<PathBuf>,
    /// How long a preview can be carried out.
    #[arg(long, value_name = "SECONDS", default_value_t = plan::TTL, value_parser = clap::value_parser!(u64).range(1..=86_400))]
    pub plan_ttl: u64,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub struct ResolveWith {
    /// Keep our side.
    #[arg(long)]
    pub ours: bool,
    /// Take their side.
    #[arg(long)]
    pub theirs: bool,
    /// Delete the file.
    #[arg(long)]
    pub delete: bool,
    /// Write this file's content as the result; `-` reads standard input.
    #[arg(long, value_name = "FILE")]
    pub content_file: Option<PathBuf>,
    /// One choice per conflicting hunk, such as `ours,theirs,both`; needs --version.
    #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "version")]
    pub take: Vec<Take>,
}

/// Asks for one page instead of the whole list.
#[derive(Debug, Args)]
pub struct Paging {
    /// Items per page, at most 200.
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,
    /// Continue after a previous page.
    #[arg(long)]
    pub cursor: Option<String>,
}

impl Paging {
    pub fn wanted(&self) -> bool {
        self.limit.is_some() || self.cursor.is_some()
    }
}

#[derive(Debug, Subcommand)]
pub enum BranchCommand {
    /// Local, remote branches and tags.
    List(Paging),
    Create {
        name: String,
        start: Option<String>,
        /// Switch to it right away.
        #[arg(long)]
        switch: bool,
    },
    Rename {
        from: String,
        to: String,
    },
    Delete {
        name: String,
        /// Even when not merged.
        #[arg(short, long)]
        force: bool,
    },
    /// Fetch, then fast-forward several local branches, checked out or not; all of them without names.
    /// Branches that diverged, or whose files would be overwritten, are skipped with a reason.
    Pull {
        names: Vec<String>,
        /// Leave branches alone that are checked out in another worktree.
        #[arg(long)]
        this_worktree_only: bool,
    },
    /// Delete local branches whose upstream was deleted, as of the last fetch; run `fetch` first.
    /// Without names, all that lose no commits.
    DeleteGone {
        names: Vec<String>,
        /// Even with commits that no other branch has; needs --yes then.
        #[arg(short, long)]
        force: bool,
    },
    /// Delete a branch on a remote; needs --yes.
    DeleteRemote {
        remote: String,
        branch: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum StashCommand {
    List,
    Push {
        #[arg(short, long)]
        message: Option<String>,
        #[arg(short = 'u', long)]
        include_untracked: bool,
    },
    Apply {
        #[arg(default_value_t = 0)]
        index: usize,
    },
    Pop {
        #[arg(default_value_t = 0)]
        index: usize,
    },
    Drop {
        index: usize,
    },
}

/// Commits to copy or take back, in any order.
#[derive(Debug, Args)]
pub struct Replay {
    #[arg(required = true, value_name = "COMMIT")]
    pub commits: Vec<String>,
    /// For a single merge commit: the parent it is compared with, counted from 1.
    #[arg(long, value_name = "N")]
    pub mainline: Option<usize>,
}

/// Blocks or lines by the numbers a listing gave them.
#[derive(Debug, Args)]
pub struct Choose {
    /// Version of the listing; refused when the blocks changed since.
    #[arg(long, value_name = "VERSION")]
    pub version: Option<String>,
    /// Such as `0,2`.
    #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "version")]
    pub blocks: Vec<usize>,
    /// `<block>:<line>` or `<block>:<first>-<last>`, such as `0:3,2:5-7`.
    #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "version", conflicts_with = "blocks", value_parser = parse_lines)]
    pub lines: Vec<Lines>,
}

/// Neighbouring lines of one block.
#[derive(Debug, Clone, Copy)]
pub struct Lines {
    block: usize,
    first: usize,
    last: usize,
}

/// More lines than any diff on screen has; a typing error must not take all memory.
const MOST_LINES: usize = 100_000;

fn parse_lines(text: &str) -> Result<Lines, String> {
    let read = || {
        let (block, lines) = text.split_once(':')?;
        let (first, last) = lines.split_once('-').unwrap_or((lines, lines));
        Some(Lines {
            block: block.parse().ok()?,
            first: first.parse().ok()?,
            last: last.parse().ok()?,
        })
    };
    read()
        .filter(|lines| lines.first <= lines.last && lines.last - lines.first < MOST_LINES)
        .ok_or_else(|| "expected <block>:<line> or <block>:<first>-<last>".to_owned())
}

impl Choose {
    pub fn choice(&self) -> Choice {
        let lines = self.lines.iter();
        Choice {
            version: self.version.clone(),
            blocks: self.blocks.clone(),
            lines: lines
                .flat_map(|lines| (lines.first..=lines.last).map(|line| (lines.block, line)))
                .collect(),
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum HandoverCommand {
    /// Every folder or branch with work in it.
    List,
    /// Commits, files, recorded steps and notes of one task.
    Show { task: String },
    /// Notes about the work in this folder.
    Notes,
    /// Blocks and lines of one changed file of a task, with the numbers `accept` takes.
    Blocks {
        task: String,
        path: String,
        /// Look at the uncommitted changes in the folder of the task instead of its commits.
        #[arg(long)]
        uncommitted: bool,
        /// Continue after a previous page.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Take a whole task over, or some of its commits, files, blocks or lines. The task itself stays as it is.
    ///
    /// Preview it with the global --dry-run, then carry out exactly that with --plan. Without a choice, all commits
    /// are brought in as `merge` does.
    #[command(group = clap::ArgGroup::new("part").multiple(false))]
    Accept {
        task: String,
        /// Copy only this commit; repeatable.
        #[arg(long = "commit", value_name = "REVISION", group = "part")]
        commits: Vec<String>,
        /// The parent a merge commit is compared with, counted from 1.
        #[arg(long, value_name = "N", requires = "commits")]
        mainline: Option<usize>,
        /// Take this file as an uncommitted change; repeatable.
        #[arg(long = "file", value_name = "PATH", group = "part")]
        files: Vec<String>,
        /// Take only the chosen blocks or lines of this file.
        #[arg(long, value_name = "PATH", group = "part", requires = "version")]
        part_of: Option<String>,
        #[command(flatten)]
        choice: Choose,
        /// Files, blocks and lines come from the uncommitted changes in the folder of the task.
        #[arg(long, conflicts_with = "commits")]
        uncommitted: bool,
        /// Only move the branch forward, never create a merge commit.
        #[arg(long, group = "mode", conflicts_with = "part")]
        ff_only: bool,
        /// Always create a merge commit.
        #[arg(long, group = "mode", conflicts_with = "part")]
        no_ff: bool,
        /// Stage everything as one change and leave the commit to you.
        #[arg(long, group = "mode", conflicts_with = "part")]
        squash: bool,
    },
    /// Leave a statement about the work in this folder. Nothing in it is checked.
    Submit {
        title: String,
        #[arg(short, long, default_value = "")]
        summary: String,
        /// `<name>=passed`, `<name>=failed` or `<name>=not_run`; repeatable.
        #[arg(long = "check", value_name = "NAME=RESULT", value_parser = handover::parse_check)]
        checks: Vec<Check>,
        /// Something still missing or uncertain; repeatable.
        #[arg(long, value_name = "TEXT")]
        unfinished: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum WorktreeCommand {
    List,
    Add {
        path: PathBuf,
        branch: String,
        /// Create the branch.
        #[arg(short = 'b', long)]
        create: bool,
    },
    Remove {
        path: PathBuf,
        /// Even with uncommitted changes; needs --yes.
        #[arg(short, long)]
        force: bool,
    },
}
