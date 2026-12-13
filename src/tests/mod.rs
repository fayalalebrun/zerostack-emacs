#![allow(unsafe_code)]

#[cfg(all(test, feature = "acp"))]
mod acp_tests;
#[cfg(all(test, feature = "advisor"))]
mod advisor_tests;
#[cfg(all(test, feature = "archmd"))]
mod archmd_tests;
#[cfg(test)]
mod atomic_write_tests;
#[cfg(test)]
mod auth_tests;
#[cfg(test)]
mod bash_tests;
#[cfg(test)]
mod btw_tests;
#[cfg(test)]
mod checker_tests;
#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod crc_tests;
#[cfg(test)]
mod edit_tests;
#[cfg(test)]
mod goal_tests;
#[cfg(test)]
mod grep_tests;
#[cfg(test)]
mod input_tests;
#[cfg(test)]
mod list_dir_tests;
#[cfg(test)]
mod logging_tests;
#[cfg(all(test, feature = "loop"))]
mod loop_tests;
#[cfg(test)]
mod main_tests;
#[cfg(test)]
mod markdown_tests;
#[cfg(all(test, feature = "mcp"))]
mod mcp_oauth_tests;
#[cfg(all(test, feature = "memory"))]
mod memory_tests;
#[cfg(test)]
mod models_catalog_tests;
#[cfg(all(test, feature = "multimodal"))]
mod multimodal_tests;
#[cfg(test)]
mod picker_tests;

#[cfg(test)]
mod compaction_state_tests;
#[cfg(test)]
mod interact_tests;
#[cfg(test)]
mod persistent_tests;
#[cfg(test)]
mod pricing_tests;
#[cfg(test)]
mod provider_tests;
#[cfg(test)]
mod renderer_tests;
#[cfg(test)]
mod session_storage_tests;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod shell_mode_tests;
#[cfg(test)]
mod shell_tests;
#[cfg(test)]
mod singleflight_tests;
#[cfg(test)]
mod slash_add_tests;
#[cfg(test)]
mod slash_init_tests;
#[cfg(all(test, unix))]
mod status_signals_tests;
#[cfg(test)]
mod statusline_tests;
#[cfg(all(test, feature = "subagents"))]
mod subagents_tests;
#[cfg(test)]
mod todo_tests;
#[cfg(test)]
mod tools_mod_tests;
#[cfg(all(test, feature = "veles"))]
mod veles_tests;
#[cfg(all(test, feature = "git-worktree"))]
mod worktree_tests;
#[cfg(test)]
mod world_state_tests;

#[cfg(test)]
mod file_tools_tests;

#[cfg(test)]
mod fast_mode_tests;
