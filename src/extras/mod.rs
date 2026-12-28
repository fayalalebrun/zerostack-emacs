#[cfg(feature = "loop")]
pub mod r#loop;

#[cfg(feature = "git-worktree")]
pub mod git_worktree;

#[cfg(all(unix, feature = "git-worktree"))]
pub mod workspace_jobs;

#[cfg(feature = "mcp")]
pub mod mcp;

#[cfg(feature = "subagents")]
pub mod subagents;

pub(crate) mod program;

pub mod emacs;

pub mod emacs_attention;

pub mod emacs_board;

#[cfg(unix)]
pub mod session_cli;

#[cfg(unix)]
pub mod remote;

#[cfg(unix)]
pub mod tracks;

#[cfg(feature = "veles")]
pub mod session_search;

#[cfg(feature = "multimodal")]
pub mod image_validate;

#[cfg(feature = "multimodal")]
pub mod multimodal;

pub mod memory;

pub mod status_signals;

pub(crate) mod truncate;
