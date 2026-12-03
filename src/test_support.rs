use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) struct TempRoot(PathBuf);

impl TempRoot {
    /// `create_dir` fails on an existing path, so a pre-existing directory is never claimed.
    fn claim(path: PathBuf) -> Self {
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl std::ops::Deref for TempRoot {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            if !std::thread::panicking() {
                panic!("removing test root {}: {error}", self.0.display());
            }
        }
    }
}

fn temp_base() -> PathBuf {
    let base = env::temp_dir();
    // macOS temp sits under the /var symlink, which managed path checks reject.
    #[cfg(not(windows))]
    let base = base.canonicalize().unwrap();
    base
}

/// Fresh test-owned directory under the system temp dir, removed on drop (including unwinding).
pub(crate) fn temp_root(label: &str) -> TempRoot {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    TempRoot::claim(temp_base().join(format!(
        "emutrim-test-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )))
}

#[test]
fn temp_roots_are_unique_owned_and_removed_after_normal_exit_and_panic() {
    let base = temp_base();
    let (first, second) = (temp_root("isolation"), temp_root("isolation"));
    assert_ne!(first.0, second.0);
    assert_eq!(first.parent(), Some(base.as_path()));
    let paths = [first.0.clone(), second.0.clone()];
    fs::write(first.join("owned"), "x").unwrap();
    drop((first, second));
    assert!(paths.iter().all(|path| !path.exists()));

    let mut unwound = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let root = temp_root("panic");
        fs::create_dir_all(root.join("managed/avd")).unwrap();
        unwound = Some(root.0.clone());
        panic!("expected test panic");
    }));
    assert!(result.is_err());
    assert!(!unwound.unwrap().exists());
}

#[test]
fn temp_root_never_claims_or_removes_a_pre_existing_directory() {
    let outer = temp_root("pre-existing");
    let unrelated = outer.join("unrelated");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("keep"), "keep").unwrap();
    let claimed = std::panic::catch_unwind(|| TempRoot::claim(unrelated.clone()));
    assert!(claimed.is_err());
    assert_eq!(fs::read_to_string(unrelated.join("keep")).unwrap(), "keep");
}

#[test]
fn concurrent_temp_roots_never_share_a_path() {
    let roots: Vec<PathBuf> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..16)
            .map(|_| {
                scope.spawn(|| {
                    (0..32)
                        .map(|_| {
                            let root = temp_root("concurrent");
                            fs::write(root.join("config.ini"), "x").unwrap();
                            root.0.clone()
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect()
    });
    let unique: std::collections::HashSet<_> = roots.iter().collect();
    assert_eq!(unique.len(), roots.len());
    assert!(roots.iter().all(|root| !root.exists()));
}
