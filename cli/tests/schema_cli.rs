use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

struct TempProject {
    root: PathBuf,
}

impl TempProject {
    fn new(tag: &str) -> Self {
        let now_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be monotonic")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "qail_cli_schema_{tag}_{}_{}",
            std::process::id(),
            now_nanos
        ));
        fs::create_dir_all(&root).expect("failed to create temp project root");
        Self { root }
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.path(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("failed to create parent dirs");
        }
        fs::write(path, content).expect("failed to write temp project file");
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn qail_bin() -> PathBuf {
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_qail") {
        let path = PathBuf::from(path);
        return if path.is_absolute() {
            path
        } else {
            std::env::current_dir()
                .expect("current_dir should be available")
                .join(path)
        };
    }

    let exe = if cfg!(windows) { "qail.exe" } else { "qail" };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .expect("cli crate should live in workspace root");
    let target_dir = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(path) => {
            let path = PathBuf::from(path);
            if path.is_absolute() {
                path
            } else {
                workspace_root.join(path)
            }
        }
        None => workspace_root.join("target"),
    };
    let fallback = target_dir.join("debug").join(exe);
    assert!(
        fallback.is_file(),
        "unable to locate qail binary at '{}' and CARGO_BIN_EXE_qail is unset",
        fallback.display()
    );
    fallback
}

fn run_qail<I, S>(cwd: &Path, args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(qail_bin())
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("failed to execute qail binary")
}

fn output_text(output: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    )
}

#[test]
fn schema_split_doctor_merge_cli_flow() {
    let project = TempProject::new("flow");
    project.write(
        "schema.qail",
        r#"
table users {
  id uuid primary_key
  email text unique
