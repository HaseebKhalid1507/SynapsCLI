//! Shared utilities for tool implementations — path expansion, ANSI stripping, IDs.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Global counter for unique subagent IDs across all dispatches. A daemon
/// reload `execv`s the process, which would restart it at 1 and hand out
/// ids the sessions' models still remember (`sa_1` aliasing a worker of the
/// previous image): reload carries it in `ReloadState::next_subagent_id`
/// and the new image calls [`seed_next_subagent_id`] before rehydrating.
pub(crate) static NEXT_SUBAGENT_ID: AtomicU64 = AtomicU64::new(1);

/// The id the next dispatched subagent will get (`sa_N`).
pub(crate) fn peek_next_subagent_id() -> u64 {
    NEXT_SUBAGENT_ID.load(Ordering::SeqCst)
}

/// Never hand out an id below `next` again. Monotonic: a lower value is a
/// no-op, so seeding from several sources is order-independent.
pub(crate) fn seed_next_subagent_id(next: u64) {
    NEXT_SUBAGENT_ID.fetch_max(next, Ordering::SeqCst);
}

/// Monotonic counter to disambiguate concurrent temp files within one process.
static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Build a unique sibling temp path for atomic write-then-rename.
///
/// Preserves the original file name (including extension) and appends a unique
/// suffix, so two files that share a stem but differ by extension (e.g. `x.md`
/// and `x.exe`) never collide on the same temp path. The suffix also carries a
/// pid + monotonic sequence so concurrent edits of the *same* file are safe too.
/// The temp path is a sibling of the target (same directory) so the subsequent
/// `rename` stays on one filesystem and remains atomic.
pub(crate) fn unique_tmp_path(path: &Path) -> PathBuf {
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(".{}.{}.{}.agent-tmp", std::process::id(), nanos, seq));
    path.with_file_name(name)
}


/// Strip ANSI escape sequences from a string.
/// Handles CSI sequences (\x1b[...X), OSC sequences (\x1b]...\x07), and simple \x1b(X) escapes.
pub(crate) fn strip_ansi(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    // CSI: consume until a letter (0x40-0x7E)
                    while let Some(&c) = chars.peek() {
                        chars.next();
                        if c.is_ascii_alphabetic() || c == '~' || c == '@' {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    // OSC: consume until BEL (\x07) or ST (\x1b\\)
                    while let Some(&c) = chars.peek() {
                        chars.next();
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                } // simple two-char escape
                None => {}
            }
        } else {
            result.push(ch);
        }
    }
    result
}

/// Windows: the folders Git Bash mounts at `/` and at `/tmp`.
#[cfg(windows)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitBashMounts {
    pub(crate) root: PathBuf,
    pub(crate) tmp: PathBuf,
}

/// Windows: a path in Git Bash's form as the Windows path Git Bash means by
/// it. The `bash` tool runs Git Bash there, so its output shows paths in that
/// form and the model hands them to `read`, `write` and the other path
/// tools. Windows reads `/c/Users/x` as `\c\Users\x` on the current drive, so
/// `write` made `C:\c\Users\x` and said it wrote the file, while `bash` kept
/// looking in `C:\Users\x`; `/tmp/x` went to `C:\tmp\x` the same way. The two
/// tools named different files with one string.
///
/// - `/c`, `/c/Users/x`: a single ASCII letter right after the first `/` is a
///   drive (`C:\`, `C:\Users\x`). This needs no `mounts`.
/// - `/tmp`, `/tmp/x`: under `mounts.tmp`. Git Bash decides that folder when
///   it starts and it is not always `%TEMP%`, so it is asked, never guessed.
/// - Any other `/x/y`, and `/` itself: under `mounts.root`, Git's own folder,
///   as `bash` reads it.
/// - `/dev/…` and `/proc/…` are not files on disk, and `//server/share` is a
///   network path: left as written. So is everything when `mounts` is `None`
///   (no Git for Windows), apart from drives.
///
/// A folder that really is `\c` at a drive's root is still reached as `C:\c`
/// or `\c`.
#[cfg(windows)]
fn git_bash_path(path: &str, mounts: Option<&GitBashMounts>) -> Option<PathBuf> {
    let rest = path.strip_prefix('/')?;
    if rest.starts_with('/') {
        return None;
    }
    let mut parts = rest.split('/').filter(|p| !p.is_empty());
    let mut native = match parts.next() {
        Some(d) if d.len() == 1 && d.as_bytes()[0].is_ascii_alphabetic() => {
            PathBuf::from(format!("{}:\\", d.to_ascii_uppercase()))
        }
        Some("dev" | "proc") => return None,
        Some("tmp") => mounts?.tmp.clone(),
        Some(first) => mounts?.root.join(first),
        None => mounts?.root.clone(),
    };
    native.extend(parts);
    Some(native)
}

/// Windows: [`GitBashMounts`] of the Git for Windows the path tools already
/// run their GNU programs from (`unix_programs`), asked once from its own
/// `cygpath`. `None` without one. The answer is the engine process's: a chat
/// whose own environment moves Git Bash's `/tmp` is not followed.
#[cfg(windows)]
fn git_bash_mounts() -> Option<&'static GitBashMounts> {
    static MOUNTS: std::sync::OnceLock<Option<GitBashMounts>> = std::sync::OnceLock::new();
    MOUNTS
        .get_or_init(|| {
            let cygpath = super::unix_programs::git_program("cygpath")?;
            let out = std::process::Command::new(cygpath)
                .args(["-w", "/", "/tmp"])
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .ok()
                .filter(|out| out.status.success())?;
            let text = String::from_utf8(out.stdout).ok()?;
            let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
            let root = PathBuf::from(lines.next()?);
            let tmp = PathBuf::from(lines.next()?);
            (root.is_absolute() && tmp.is_absolute()).then_some(GitBashMounts { root, tmp })
        })
        .as_ref()
}

/// The folder `~` stands for: `HOME`. On Windows nothing sets `HOME` for a
/// program started outside Git Bash, so `~/x` stayed a folder named `~` in
/// the chat's folder; there it falls back to `USERPROFILE`, which is what
/// Git Bash itself makes `HOME` from.
fn home_var() -> Option<String> {
    let home = std::env::var("HOME").ok();
    #[cfg(windows)]
    let home = home
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var("USERPROFILE").ok());
    home
}

pub(crate) fn expand_path(path: &str) -> PathBuf {
    #[cfg(windows)]
    {
        // A drive needs no lookup; anything else rooted at `/` asks Git Bash.
        let native = git_bash_path(path, None).or_else(|| {
            (path.starts_with('/') && !path.starts_with("//"))
                .then(|| git_bash_path(path, git_bash_mounts()))
                .flatten()
        });
        if let Some(native) = native {
            return native;
        }
    }
    if path.starts_with("~/") {
        if let Some(home) = home_var() {
            return PathBuf::from(home).join(path.strip_prefix("~/").unwrap());
        }
    } else if path == "~" {
        if let Some(home) = home_var() {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(path)
}

/// Expand `raw` (tilde-aware) and, when `cwd` is `Some`, anchor a relative
/// path to it. `None` returns the expanded path untouched — still relative,
/// resolved by the OS against the process cwd exactly as before (§3.4).
pub(crate) fn resolve_path_in(raw: &str, cwd: Option<&std::path::Path>) -> PathBuf {
    let expanded = expand_path(raw);
    match cwd {
        Some(base) if expanded.is_relative() => base.join(expanded),
        _ => expanded,
    }
}

/// A path handed to an external command (`ls`) must never be parsed as an
/// option. With no session cwd a relative path reaches argv verbatim, so
/// `-R` would become an option (01 I3). Prefix `./` instead of relying on
/// `--`: same file, never an option. (`!`, `(`, `)` and `,` are covered too:
/// GNU find, which this once guarded, read them as expressions.)
pub(crate) fn path_arg_never_option(path: std::path::PathBuf) -> std::path::PathBuf {
    let first = path.as_os_str().as_encoded_bytes().first().copied();
    if matches!(first, Some(b'-' | b'!' | b'(' | b')' | b',')) {
        std::path::Path::new(".").join(path)
    } else {
        path
    }
}

/// Task 24/CP-11: deterministic, symlink-aware concurrency identity for a
/// path-target mutating tool, preserving KERNEL resolution order: each
/// component is resolved incrementally, so a directory symlink is resolved
/// BEFORE any later `..` applies (`a/link/../x` keys under the parent of
/// `link`'s TARGET, never the lexical parent `a`). Components past the
/// deepest existing prefix (create targets) are appended unresolved; a `..`
/// inside that suffix pops suffix components only (nothing there exists yet,
/// so no symlink can be traversed), and a `..` that empties the suffix walks
/// the canonical — symlink-free — resolved prefix, which is kernel-correct.
/// Any resolution ambiguity (dangling/unreadable symlink, permission error)
/// yields `None`, which the write/edit tools map to the single conservative
/// global mutation lane (`ConcurrencyKey::Serialize`) rather than risking
/// concurrent writes to one actual target.
///
/// TOCTOU limitation (documented residual, Moderate): this is scheduling
/// identity, not a filesystem lock. A symlink can be swapped after
/// resolution; write/edit must retain their own filesystem safety policy
/// for the actual mutation.
///
/// A relative `raw` is resolved in `cwd`, the folder of the chat making the
/// call, by the function write/edit resolve their target with
/// ([`resolve_path_in`]): the key names the file the call will touch. Under
/// the daemon the process folder is not that folder, and a key made there
/// put `notes.md` and `<chat>/notes.md`, one file, in two lanes. `None` is a
/// call with no folder of its own: the process folder.
pub(crate) fn canonical_path_key_in(raw: &str, cwd: Option<&std::path::Path>) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    let resolved_in = resolve_path_in(raw, cwd);
    let absolute = if resolved_in.is_absolute() {
        resolved_in
    } else {
        std::env::current_dir().ok()?.join(resolved_in)
    };

    use std::path::Component;
    // `resolved` is always canonical (every symlink resolved) and existing;
    // `suffix` holds the not-yet-existing tail in order.
    let mut resolved = std::path::PathBuf::new();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
            Component::RootDir => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if suffix.pop().is_some() {
                    continue;
                }
                // Kernel semantics on the canonical prefix: `/..` is `/`;
                // otherwise pop one real (symlink-free) directory.
                let is_root = resolved.parent().is_none();
                if !is_root && !resolved.pop() {
                    return None;
                }
            }
            Component::Normal(name) => {
                if !suffix.is_empty() {
                    suffix.push(name.to_os_string());
                    continue;
                }
                let candidate = resolved.join(name);
                match std::fs::symlink_metadata(&candidate) {
                    Ok(_) => {
                        // Exists (possibly a symlink): resolve it NOW so any
                        // later `..` walks the actual target's parent.
                        resolved = std::fs::canonicalize(&candidate).ok()?;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        suffix.push(name.to_os_string());
                    }
                    // Permission or other inspection failure: ambiguous —
                    // fall back to the conservative global mutation lane.
                    Err(_) => return None,
                }
            }
        }
    }
    for component in suffix {
        resolved.push(component);
    }
    Some(resolved.to_string_lossy().to_string())
}

/// [`canonical_path_key_in`] for a call with no folder of its own.
#[cfg(test)]
pub(crate) fn canonical_path_key(raw: &str) -> Option<String> {
    canonical_path_key_in(raw, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    /// A relative path is keyed in the chat's folder, not the process's: it
    /// has the key of the same file spelled absolutely, two chats' same
    /// relative path are two keys, and neither is the key of that name in
    /// the folder the process runs in.
    #[test]
    fn canonical_path_key_in_resolves_a_relative_path_in_the_chats_folder() {
        let (chat_a, chat_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let in_a = canonical_path_key_in("notes.md", Some(chat_a.path()));
        let in_b = canonical_path_key_in("notes.md", Some(chat_b.path()));
        let absolute = |dir: &std::path::Path| {
            canonical_path_key_in(dir.join("notes.md").to_str().unwrap(), None)
        };
        assert!(in_a.is_some() && in_b.is_some());
        assert_eq!(in_a, absolute(chat_a.path()));
        assert_eq!(in_b, absolute(chat_b.path()));
        assert_ne!(in_a, in_b);
        let in_the_process_folder = canonical_path_key_in("notes.md", None);
        assert_eq!(
            in_the_process_folder,
            absolute(&std::env::current_dir().unwrap())
        );
        assert_ne!(in_a, in_the_process_folder);
        // An absolute path is the same key from any folder.
        assert_eq!(
            canonical_path_key_in(
                chat_a.path().join("notes.md").to_str().unwrap(),
                Some(chat_b.path())
            ),
            in_a
        );
    }

    /// Seeding is monotonic: a reload's floor raises the counter, a lower
    /// seed never lowers it (other tests dispatch concurrently: inequalities).
    #[test]
    fn seed_next_subagent_id_only_raises() {
        let floor = peek_next_subagent_id() + 1_000;
        seed_next_subagent_id(floor);
        assert!(peek_next_subagent_id() >= floor);
        seed_next_subagent_id(1);
        assert!(peek_next_subagent_id() >= floor);
        assert!(NEXT_SUBAGENT_ID.fetch_add(1, Ordering::Relaxed) >= floor);
    }

    #[test]
    fn resolve_path_in_anchors_relative_to_cwd() {
        let base = std::path::Path::new("/tmp/synaps-cwd-test");
        assert_eq!(
            resolve_path_in("rel/file.txt", Some(base)),
            base.join("rel/file.txt")
        );
        // Windows reads `/abs` as Git Bash does, when there is one (see
        // `a_git_bash_path_follows_git_bashs_mounts`).
        #[cfg(not(windows))]
        assert_eq!(
            resolve_path_in("/abs/file.txt", Some(base)),
            PathBuf::from("/abs/file.txt")
        );
    }

    /// A path `bash` (Git Bash) printed names the same file for the path
    /// tools, whatever the chat's folder: before, `/c/_git/notes.json` was
    /// written to `C:\c\_git\notes.json`.
    #[cfg(windows)]
    #[test]
    fn a_git_bash_drive_path_is_the_windows_path_it_names() {
        for (raw, want) in [
            ("/c/_git/notes.json", r"C:\_git\notes.json"),
            ("/C/_git/notes.json", r"C:\_git\notes.json"),
            ("/d/a/b", r"D:\a\b"),
            ("/c", r"C:\"),
            ("/c/", r"C:\"),
        ] {
            assert_eq!(expand_path(raw).to_str(), Some(want), "{raw}");
            let chat = std::path::Path::new(r"D:\chat");
            assert_eq!(
                resolve_path_in(raw, Some(chat)).to_str(),
                Some(want),
                "{raw}"
            );
        }
        // Never a Git Bash path, with Git for Windows or without: as written.
        for raw in [
            "//c/x",
            "//server/share/x",
            "c/x",
            r"C:\x",
            "C:/x",
            r"\c\x",
            "",
        ] {
            assert_eq!(expand_path(raw).to_str(), Some(raw), "{raw}");
        }
    }

    /// `/tmp` and the rest of Git Bash's tree go where Git Bash mounts them
    /// (before, `/tmp/x.py` was written to `C:\tmp\x.py`); without Git for
    /// Windows only a drive is known.
    #[cfg(windows)]
    #[test]
    fn a_git_bash_path_follows_git_bashs_mounts() {
        let mounts = GitBashMounts {
            root: PathBuf::from(r"C:\Program Files\Git"),
            tmp: PathBuf::from(r"C:\Users\x\AppData\Local\Temp"),
        };
        let with = |raw: &str| git_bash_path(raw, Some(&mounts));
        let shown = |p: Option<PathBuf>| p.map(|p| p.to_str().unwrap().to_string());
        for (raw, want) in [
            ("/tmp", r"C:\Users\x\AppData\Local\Temp"),
            ("/tmp/", r"C:\Users\x\AppData\Local\Temp"),
            ("/tmp/a/b.py", r"C:\Users\x\AppData\Local\Temp\a\b.py"),
            ("/", r"C:\Program Files\Git"),
            ("/etc/fstab", r"C:\Program Files\Git\etc\fstab"),
            ("/usr/bin/ls.exe", r"C:\Program Files\Git\usr\bin\ls.exe"),
            // Only `/tmp` is the mount: another case, or a longer name, is in Git's folder.
            ("/TMP/x", r"C:\Program Files\Git\TMP\x"),
            ("/tmpfile", r"C:\Program Files\Git\tmpfile"),
            ("/cc/x", r"C:\Program Files\Git\cc\x"),
            ("/1/x", r"C:\Program Files\Git\1\x"),
            // A drive never asks the mounts.
            ("/c/tmp/x", r"C:\tmp\x"),
        ] {
            assert_eq!(shown(with(raw)).as_deref(), Some(want), "{raw}");
        }
        for raw in [
            "/dev/null",
            "/proc/cpuinfo",
            "//tmp/x",
            "tmp/x",
            "~/x",
            r"C:\tmp\x",
            "",
        ] {
            assert_eq!(with(raw), None, "{raw}");
        }
        // Without Git for Windows: drives only.
        assert_eq!(shown(git_bash_path("/c/x", None)).as_deref(), Some(r"C:\x"));
        for raw in ["/tmp/x", "/etc/fstab", "/"] {
            assert_eq!(git_bash_path(raw, None), None, "{raw}");
        }
    }

    /// With no `HOME` (a Windows program started outside Git Bash), `~` is
    /// the user's folder, not a folder named `~` in the chat's folder.
    #[cfg(windows)]
    #[test]
    fn a_tilde_is_the_users_folder_when_home_is_not_set() {
        if std::env::var_os("HOME").is_some() {
            return; // `HOME` wins, as before; this run can't show the fallback.
        }
        let profile = std::env::var("USERPROFILE").unwrap();
        assert_eq!(expand_path("~"), PathBuf::from(&profile));
        assert_eq!(
            expand_path("~/notes.md"),
            PathBuf::from(&profile).join("notes.md")
        );
    }

    #[test]
    fn resolve_path_in_none_is_byte_identical_to_expand_path() {
        for raw in ["rel/file.txt", "./x", "/abs", "~/foo", "~"] {
            assert_eq!(resolve_path_in(raw, None), expand_path(raw), "{raw}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn canonical_path_key_resolves_directory_symlink_alias_for_existing_leaf() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("file.txt"), "x").unwrap();
        let alias = tmp.path().join("alias");
        symlink(&real, &alias).unwrap();
        assert_eq!(
            canonical_path_key(real.join("file.txt").to_str().unwrap()),
            canonical_path_key(alias.join("file.txt").to_str().unwrap())
        );
    }

    #[cfg(unix)]
    #[test]
    fn canonical_path_key_resolves_directory_symlink_alias_for_missing_leaf() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let alias = tmp.path().join("alias");
        symlink(&real, &alias).unwrap();
        assert_eq!(
            canonical_path_key(real.join("new/file.txt").to_str().unwrap()),
            canonical_path_key(alias.join("new/file.txt").to_str().unwrap())
        );
    }

    /// Kernel semantics: in `a/link/../x`, the symlink `link` is resolved
    /// BEFORE `..` applies — `..` walks up from the symlink's TARGET, not
    /// from its lexical parent. Same actual target ⇒ same key; the lexical
    /// misread (`a/x`) must NOT share the key.
    #[cfg(unix)]
    #[test]
    fn canonical_path_key_resolves_symlink_before_parent_traversal() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::TempDir::new().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        // a/link -> b, so a/link/.. is tmp (parent of b), NOT a.
        symlink(&b, a.join("link")).unwrap();

        let through_link = canonical_path_key(a.join("link/../x.txt").to_str().unwrap());
        assert_eq!(
            through_link,
            canonical_path_key(tmp.path().join("x.txt").to_str().unwrap()),
            "same actual kernel target must share one serialization key"
        );
        assert_ne!(
            through_link,
            canonical_path_key(a.join("x.txt").to_str().unwrap()),
            "distinct actual targets must not share a key via lexical .. collapse"
        );
    }

    /// Deeper variant: the symlink points into a NESTED directory, so the
    /// kernel parent after traversal is the nested target's parent.
    #[cfg(unix)]
    #[test]
    fn canonical_path_key_symlink_parent_traversal_lands_in_target_parent() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::TempDir::new().unwrap();
        let nest = tmp.path().join("deep/nest");
        std::fs::create_dir_all(&nest).unwrap();
        let link = tmp.path().join("l");
        symlink(&nest, &link).unwrap();
        assert_eq!(
            canonical_path_key(link.join("../f.txt").to_str().unwrap()),
            canonical_path_key(tmp.path().join("deep/f.txt").to_str().unwrap()),
            "l/../f must key to the symlink target's parent, deep/f"
        );
    }

    /// `..` inside the NONEXISTENT suffix pops suffix components only; a
    /// `..` that empties the suffix applies to the canonical resolved
    /// prefix (which contains no symlinks, so popping is kernel-correct).
    #[cfg(unix)]
    #[test]
    fn canonical_path_key_parent_traversal_after_missing_components() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        assert_eq!(
            canonical_path_key(real.join("m1/m2/../f.txt").to_str().unwrap()),
            canonical_path_key(real.join("m1/f.txt").to_str().unwrap()),
            ".. inside the missing suffix pops the missing component"
        );
        // Suffix fully popped, then `..` walks the canonical prefix: with
        // b_link -> real, `b_link/miss/../x` keys to real/x (create-parents
        // semantics: mkdir(miss) then kernel-resolves miss/.. back to real).
        let b_link = tmp.path().join("b_link");
        symlink(&real, &b_link).unwrap();
        assert_eq!(
            canonical_path_key(b_link.join("miss/../x.txt").to_str().unwrap()),
            canonical_path_key(real.join("x.txt").to_str().unwrap()),
        );
    }

    /// A dangling symlink component cannot be canonicalized without guessing
    /// kernel behavior — the key must be None so the scheduler falls back to
    /// the single conservative global mutation lane.
    #[cfg(unix)]
    #[test]
    fn canonical_path_key_dangling_symlink_falls_back_to_conservative_lane() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::TempDir::new().unwrap();
        let dangling = tmp.path().join("dangling");
        symlink(tmp.path().join("void"), &dangling).unwrap();
        assert_eq!(
            canonical_path_key(dangling.join("f.txt").to_str().unwrap()),
            None,
            "unresolvable symlink component must yield the conservative lane"
        );
    }

    /// Kernel semantics at the root: `/..` is `/`, never an error.
    #[test]
    fn canonical_path_key_root_parent_stays_at_root() {
        let tmp = tempfile::TempDir::new().unwrap();
        let under_root = format!("/..{}", tmp.path().join("r.txt").display());
        assert_eq!(
            canonical_path_key(&under_root),
            canonical_path_key(tmp.path().join("r.txt").to_str().unwrap()),
        );
    }

    #[test]
    fn test_expand_path_home_prefix() {
        let home = env::var("HOME").expect("HOME env var should be set");
        let result = expand_path("~/foo");
        assert_eq!(result, PathBuf::from(home).join("foo"));
    }

    #[test]
    fn test_expand_path_tilde_alone() {
        let home = env::var("HOME").expect("HOME env var should be set");
        let result = expand_path("~");
        assert_eq!(result, PathBuf::from(home));
    }

    #[test]
    fn test_expand_path_absolute_unchanged() {
        // Windows: `/absolute/path` is a Git Bash path there
        // (`a_git_bash_path_follows_git_bashs_mounts`); an absolute path is a drive's.
        #[cfg(not(windows))]
        let raw = "/absolute/path";
        #[cfg(windows)]
        let raw = r"C:\absolute\path";
        assert_eq!(expand_path(raw), PathBuf::from(raw));
    }

    #[test]
    fn test_expand_path_relative_unchanged() {
        let result = expand_path("relative/path");
        assert_eq!(result, PathBuf::from("relative/path"));
    }
}
