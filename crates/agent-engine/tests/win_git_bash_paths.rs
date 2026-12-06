//! Windows: a path in Git Bash's form (`/c/Users/x`) names the same file for
//! the path tools as it does for `bash`.
//!
//! The `bash` tool runs Git Bash there, so the model sees paths in that form
//! and hands them to `write`, `read` and the others. Read as a Windows path,
//! `/c/Users/x` is `\c\Users\x` on the current drive: `write` made
//! `C:\c\Users\x` and reported success, `read` read it back from there, and
//! `bash` found nothing at the place the model meant.
#![cfg(windows)]

use std::path::Path;

use agent_engine::tools::{
    ReadTool, Tool, ToolCapabilities, ToolChannels, ToolContext, ToolLimits, WriteTool,
};
use serde_json::json;

fn ctx(cwd: &Path) -> ToolContext {
    ToolContext {
        channels: ToolChannels {
            tx_delta: None,
            tx_events: None,
        },
        capabilities: ToolCapabilities {
            session_allow_all: None,
            launch_cancel: None,
            memory_backend: None,
            telemetry: None,
            tool_register_tx: None,
            session_manager: None,
            subagent_registry: None,
            event_queue: None,
            delegation_parent: None,
            codex_parent_plan: None,
            secret_prompt: None,
            orchestration: None,
            tool_activation: None,
            mcp_leases: None,
            extension_leases: None,
            cwd: Some(cwd.to_path_buf()),
            env: None,
            env_stripped: Vec::new(),
            env_warned: Default::default(),
            session_id: None,
            hook_bus: None,
            continuation: None,
        },
        limits: ToolLimits {
            max_tool_output: 30000,
            max_tool_buffer: 256 * 1024,
            bash_timeout: 30,
            bash_max_timeout: 300,
            subagent_timeout: 300,
        },
    }
}

/// `C:\Users\x\y` as Git Bash prints it: `/c/Users/x/y`.
fn git_bash_form(native: &Path) -> String {
    let s = native.to_str().expect("a UTF-8 temp path");
    let (drive, rest) = s.split_once(':').expect("a drive path");
    format!("/{}{}", drive.to_ascii_lowercase(), rest.replace('\\', "/"))
}

#[tokio::test]
async fn write_and_read_take_a_git_bash_path_as_the_file_bash_means() {
    let tmp = tempfile::TempDir::new().unwrap();
    // The canonical form without `\\?\`: a plain drive path, as bash shows it.
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let root = Path::new(root.to_str().unwrap().trim_start_matches(r"\\?\")).to_path_buf();
    let chat = root.join("chat");
    std::fs::create_dir(&chat).unwrap();
    let target = root.join("out").join("notes.json");
    let asked = git_bash_form(&target);
    assert!(asked.starts_with('/') && !asked.contains('\\'), "{asked}");

    let said = WriteTool
        .execute(
            json!({ "path": asked, "content": "{\"ok\":true}\n" }),
            ctx(&chat),
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "{\"ok\":true}\n",
        "the file is where bash would look for it; write said: {said:?}"
    );
    // Nothing was made under a folder named for the drive letter.
    let (drive, _) = root.to_str().unwrap().split_once(':').unwrap();
    let wrong = Path::new(&format!("{drive}:\\{}", drive.to_ascii_lowercase()))
        .join(root.strip_prefix(format!("{drive}:\\")).unwrap())
        .join("out");
    assert!(!wrong.exists(), "{} was made", wrong.display());

    let read = ReadTool
        .execute(json!({ "path": git_bash_form(&target) }), ctx(&chat))
        .await
        .unwrap();
    assert!(format!("{read:?}").contains("ok"), "read gave {read:?}");
}

/// Git for Windows' `cygpath`, in its standard place; `None` skips the test.
fn cygpath(posix: &str) -> Option<String> {
    let exe = Path::new(&std::env::var_os("ProgramFiles")?).join(r"Git\usr\bin\cygpath.exe");
    let out = std::process::Command::new(exe)
        .args(["-w", posix])
        .output()
        .ok()?;
    let native = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !native.is_empty()).then_some(native)
}

/// `/tmp` and `/` are the folders Git Bash mounts there, not `C:\tmp` and
/// the drive's root: `ls` shows the same listing for the Git Bash path as
/// for the Windows path `cygpath` gives for it.
#[tokio::test]
async fn ls_reads_tmp_and_root_where_git_bash_mounts_them() {
    use agent_engine::tools::LsTool;
    let tmp = tempfile::TempDir::new().unwrap();
    for posix in ["/", "/tmp"] {
        let Some(native) = cygpath(posix) else {
            eprintln!("no Git for Windows cygpath: skipped");
            return;
        };
        let by_git_bash_path = LsTool
            .execute(json!({ "path": posix }), ctx(tmp.path()))
            .await
            .unwrap();
        let by_windows_path = LsTool
            .execute(json!({ "path": native }), ctx(tmp.path()))
            .await
            .unwrap();
        assert_eq!(
            format!("{by_git_bash_path:?}"),
            format!("{by_windows_path:?}"),
            "{posix} is {native}"
        );
    }
}
