When compiling zerostack:
- Use `nix develop --file shell.nix` (or `nix-shell`) to enter the development shell before any cargo command; the repository has no `flake.nix`, so plain `nix develop` fails
- Never run `cargo build`
- Don't use `--release` during development
- Never run `cargo check` (instead use `cargo test`)
- Always run `cargo fmt`
- Always run `nix develop --file shell.nix --command cargo install --path . --debug` (or `cargo install --path . --debug` inside the shell)
- After installing, run `nix develop --file shell.nix --command bash scripts/test-static-install.sh` to verify the installed binary is static
- Run `cargo test` if you want to check all unit tests

Important notes:
- Never run cargo outside the development shell. On x86-64 and ARM64 Linux the shell sets `CARGO_BUILD_TARGET` to the static musl target; outside it `cargo install` builds a dynamically linked binary against Nix glibc that cannot run on remote hosts and makes the Emacs board show them as unreachable (`emacs-remote` uploads and executes the local binary).
- Always write tests when writing new non-TUI code.
- Always update docs/ files when needed.
- If adding or editing slash commands, edit the slash commands `/` picker in the TUI.
