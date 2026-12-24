//! Command line definition.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use gitxium_core::handover::Check;

use crate::{conflicts::Take, handover, plan, policy::Level};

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
    /// Who last changed each line.
    Blame {
        path: String,
        #[arg(long)]
        revision: Option<String>,
        /// `start,end`, one-based and inclusive.
        #[arg(short = 'L', long, value_name = "START,END")]
        lines: Option<String>,
    },
    /// Stage files.
    Stage(Paths),
    /// Remove files from the index.
    Unstage(Paths),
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
    Fetch { remote: Option<String> },
    /// Fetch and integrate the current branch; fast-forward only by default.
    Pull {
        #[arg(long, conflicts_with = "rebase")]
        merge: bool,
        #[arg(long)]
        rebase: bool,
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
    Check,
    /// Serve the Model Context Protocol on standard input and output.
    Mcp(McpOptions),
    /// What this version offers to agents, and its limits.
    Capabilities,
    /// Open the desktop app.
    Open { path: Option<PathBuf> },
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

#[derive(Debug, Subcommand)]
pub enum HandoverCommand {
    /// Every folder or branch with work in it.
    List,
    /// Commits, files, recorded steps and notes of one task.
    Show { task: String },
    /// Notes about the work in this folder.
    Notes,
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
