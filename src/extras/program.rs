//! Where the zerostack executable is. Reinstalling replaces the file a running
//! daemon was started from, so `current_exe()` then names an unlinked image.
//! Which answer is right depends on who resolves the path.

use std::io;
use std::path::{Path, PathBuf};

/// The running image, for this process to spawn or read itself. `/proc` names
/// the live inode: it survives a reinstall and is the build that is running.
/// The kernel resolves it against the caller, so a path handed to another
/// process (a service manager, an editor) must come from [`installed_program`].
pub(crate) fn live_image() -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let live = Path::new("/proc/self/exe");
        if live.exists() {
            return Ok(live.to_path_buf());
        }
    }
    std::env::current_exe()
}

/// A path another process resolves later; it has to name a file that exists by
/// then. The recorded name is preferred, because after a reinstall it holds the
/// newly installed binary, which is what a new daemon should run.
pub(crate) fn installed_program() -> io::Result<PathBuf> {
    let current = std::env::current_exe()?;
    if current.exists() {
        return Ok(current);
    }
    // Linux reports an unlinked image as "<path> (deleted)".
    if let Some(name) = current.to_str().and_then(|p| p.strip_suffix(" (deleted)")) {
        let replacement = PathBuf::from(name);
        if replacement.exists() {
            return Ok(replacement);
        }
    }
    on_path("zerostack").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "{} no longer exists and zerostack is not on PATH",
                current.display()
            ),
        )
    })
}

fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_image_is_the_running_process_image() {
        let path = live_image().unwrap();
        assert!(path.exists());
        #[cfg(target_os = "linux")]
        assert_eq!(path, Path::new("/proc/self/exe"));
    }

    #[test]
    fn installed_program_prefers_the_file_the_name_holds() {
        assert_eq!(
            installed_program().unwrap(),
            std::env::current_exe().unwrap()
        );
    }

    /// A reinstall unlinks the running image and writes the new binary under
    /// the same name. Spawning or reading this process's own image still works
    /// through `/proc`; a path for another process gets the replacement.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_replaced_binary_answers_both_questions() {
        let owned = std::env::current_exe().unwrap();
        let dir = owned
            .parent()
            .unwrap()
            .join(format!("zerostack-program-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let copy = dir.join("zerostack");
        std::fs::copy(&owned, &copy).unwrap();
        let output = std::process::Command::new(&copy)
            .args([
                "--exact",
                "extras::program::tests::replaced_binary_child",
                "--nocapture",
            ])
            .env("ZEROSTACK_TEST_REPLACED_BINARY", &copy)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.contains("LIVE_IMAGE_OK"), "{stdout}");
        assert!(stdout.contains("INSTALLED_PROGRAM_OK"), "{stdout}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn replaced_binary_child() {
        let Some(copy) = std::env::var_os("ZEROSTACK_TEST_REPLACED_BINARY") else {
            return;
        };
        let copy = PathBuf::from(copy);
        let replacement = b"new build";
        std::fs::remove_file(&copy).unwrap();
        std::fs::write(&copy, replacement).unwrap();
        assert!(!std::env::current_exe().unwrap().exists());

        let image = std::fs::read(live_image().unwrap()).unwrap();
        assert!(
            image.len() > replacement.len(),
            "the live image must be the running build, not the replacement"
        );
        println!("LIVE_IMAGE_OK");

        let installed = installed_program().unwrap();
        assert_eq!(installed, copy);
        assert_eq!(std::fs::read(&installed).unwrap(), replacement);
        println!("INSTALLED_PROGRAM_OK");
    }
}
