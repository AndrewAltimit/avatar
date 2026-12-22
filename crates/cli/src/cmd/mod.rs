//! Per-command-group modules for the `avatar` binary. Each submodule owns one command group's
//! clap arg structs, handlers, and formatters; `main.rs` keeps only the top-level `Cli`/`Command`
//! enum and the `run()` dispatcher. Shared helpers used by more than one group live here.

pub mod anim_gen;
pub mod asset;
pub mod describe;
pub mod fbx;
pub mod lint;
pub mod mcp;
pub mod migrate;
pub mod osc;
pub mod physbone;
pub mod render;
pub mod replay;
pub mod schema;
pub mod stats;
pub mod toggle;
pub mod unitypackage;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result, bail};

/// Emit a fully-rendered report to a file (when `output` is set) or stdout (otherwise). The text
/// is the complete report — human or `--json` — already formatted by the caller; a trailing newline
/// is added so a redirected file ends cleanly. Used by `lint` and `stats` for their `-o/--output`.
pub(crate) fn emit_report(output: Option<&Path>, text: &str) -> Result<()> {
    match output {
        Some(path) => {
            std::fs::write(path, format!("{text}\n"))
                .with_context(|| format!("writing report to {}", path.display()))?;
            eprintln!("wrote {}", path.display());
        }
        None => println!("{text}"),
    }
    Ok(())
}

/// Common write-safety flags for the generator commands (`anim-gen …`), so an agent can preview a
/// change and never silently clobber an existing asset. Mirror these on each generator's `Args`.
#[derive(clap::Args, Debug, Clone, Copy)]
pub(crate) struct WriteGuard {
    /// Preview only: report what would be written (and to where) without touching the filesystem.
    #[arg(long)]
    pub dry_run: bool,
    /// Allow overwriting an existing output file (otherwise the write is refused).
    #[arg(long)]
    pub force: bool,
}

/// Write generated `text` to `output` under the [`WriteGuard`] policy: stdout is always allowed; a
/// file write is reported-and-skipped under `--dry-run`, and refused (rather than clobbering) when
/// the file already exists without `--force`. Returns whether bytes were actually written.
pub(crate) fn write_out_guarded(
    output: Option<&Path>,
    text: &str,
    guard: WriteGuard,
) -> Result<bool> {
    let Some(path) = output else {
        // No file target: in dry-run we still suppress output so the command is a pure preview.
        if guard.dry_run {
            eprintln!("dry run: would write {} byte(s) to stdout", text.len());
            return Ok(false);
        }
        print!("{text}");
        return Ok(true);
    };
    write_files_guarded(&[(path, text)], guard)
}

/// [`write_out_guarded`] for a set of files that belong together: the policy is checked for all of
/// them before any is written, and each is replaced atomically, so a failure cannot leave a file
/// half-written or (short of the final renames failing) an incomplete set.
pub(crate) fn write_files_guarded(files: &[(&Path, &str)], guard: WriteGuard) -> Result<bool> {
    if guard.dry_run {
        for (path, text) in files {
            let exists = if path.exists() {
                " (would overwrite)"
            } else {
                ""
            };
            eprintln!(
                "dry run: would write {} byte(s) to {}{exists}",
                text.len(),
                path.display()
            );
        }
        return Ok(false);
    }
    if !guard.force
        && let Some((path, _)) = files.iter().find(|(path, _)| path.exists())
    {
        bail!(
            "refusing to overwrite existing file {} (pass --force to overwrite, or --dry-run to preview)",
            path.display()
        );
    }
    let staged = files
        .iter()
        .map(|(path, text)| {
            if is_device(path) {
                return Ok(None); // nothing to rename over; written directly below
            }
            StagedWrite::new(path, text)
                .map(Some)
                .with_context(|| format!("writing {}", path.display()))
        })
        .collect::<Result<Vec<_>>>()?;
    for (staged, (path, text)) in staged.into_iter().zip(files) {
        match staged {
            Some(staged) => staged.commit(),
            None => std::fs::write(path, text),
        }
        .with_context(|| format!("writing {}", path.display()))?;
        eprintln!("wrote {}", path.display());
    }
    Ok(true)
}

/// Whether `path` names a device or pipe (`/dev/null`, `/dev/stdout`, `NUL`) rather than a file.
fn is_device(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| !m.is_file() && !m.is_dir())
        || cfg!(windows)
            && std::path::absolute(path).is_ok_and(|p| p.to_string_lossy().starts_with(r"\\.\"))
}

/// New contents for a file, complete on disk under a temporary name in the same directory.
/// [`commit`](Self::commit) renames it into place; dropping it uncommitted deletes it.
struct StagedWrite {
    temp: PathBuf,
    target: PathBuf,
}

impl StagedWrite {
    fn new(path: &Path, text: &str) -> Result<Self> {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        // Write through a symlink, as a plain write would, instead of replacing the link.
        let target = if path.is_symlink() {
            std::fs::canonicalize(path)?
        } else {
            path.to_path_buf()
        };
        let existing = std::fs::metadata(&target).ok();
        if let Some(meta) = &existing {
            if !meta.is_file() {
                bail!("not a regular file");
            }
            // A rename may succeed over a read-only file; a plain write would not.
            if meta.permissions().readonly() {
                bail!("the file is read-only");
            }
        }
        let name = target.file_name().context("not a file path")?;
        // Unity ignores dot-files, so an open editor does not import the temporary one.
        let temp = target.with_file_name(format!(
            ".{}.{}-{}.tmp",
            name.to_string_lossy(),
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        // Declared before `file`, so on an error the handle is closed before the file is deleted.
        let staged = StagedWrite { temp, target };
        let mut file = std::fs::File::create_new(&staged.temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        if let Some(meta) = existing {
            file.set_permissions(meta.permissions())?;
        }
        Ok(staged)
    }

    fn commit(self) -> std::io::Result<()> {
        // On success `drop` finds nothing left to delete.
        std::fs::rename(&self.temp, &self.target)
    }
}

impl Drop for StagedWrite {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.temp);
    }
}

/// Parse a bool from the usual textual spellings (`true`/`false`, `1`/`0`, `on`/`off`).
pub(crate) fn parse_bool(s: &str) -> Result<bool> {
    parse_bool_opt(s).with_context(|| format!("'{s}' is not a boolean (try true/false)"))
}

pub(crate) fn parse_bool_opt(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Some(true),
        "false" | "0" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// Helpers for the in-crate command tests: a self-deleting directory, and running a parsed command.
#[cfg(test)]
pub(crate) mod testutil {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    use clap::Parser;

    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("avatar-cli-unit-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }

        /// Write `text` to `name` in the directory, returning the path as a string argument.
        pub fn file(&self, name: &str, text: &str) -> String {
            let p = self.0.join(name);
            std::fs::write(&p, text).unwrap();
            p.to_str().unwrap().to_string()
        }

        /// The names of everything in the directory, sorted.
        pub fn entries(&self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub fn parse(args: &[&str]) -> crate::Command {
        crate::Cli::try_parse_from(std::iter::once(&"avatar").chain(args))
            .unwrap_or_else(|e| panic!("{e}"))
            .command
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::TempDir;
    use super::*;

    const FORCE: WriteGuard = WriteGuard {
        dry_run: false,
        force: true,
    };

    /// A hard link to the target keeps the old bytes when the write is temp-then-rename, and
    /// sees the new ones when the file is truncated and rewritten in place.
    #[test]
    fn guarded_overwrite_replaces_the_file_atomically() {
        let dir = TempDir::new();
        let target = PathBuf::from(dir.file("a.asset", "old"));
        let link = dir.path().join("link");
        std::fs::hard_link(&target, &link).unwrap();
        assert!(write_out_guarded(Some(&target), "new", FORCE).unwrap());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "old");
        assert_eq!(dir.entries(), ["a.asset", "link"], "no temp file left");
    }

    #[test]
    fn a_failed_write_leaves_the_target_and_no_temp_file() {
        let dir = TempDir::new();
        let target = PathBuf::from(dir.file("a.asset", "old"));
        let writable = std::fs::metadata(&target).unwrap().permissions();
        let mut readonly = writable.clone();
        readonly.set_readonly(true);
        std::fs::set_permissions(&target, readonly).unwrap();
        let r = write_out_guarded(Some(&target), "new", FORCE);
        std::fs::set_permissions(&target, writable).unwrap();
        assert!(r.is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(dir.entries(), ["a.asset"]);

        // A device has nothing to rename over.
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        write_out_guarded(Some(Path::new(null)), "new", FORCE).unwrap();

        // The target is a directory: refused, and nothing is left beside it.
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        assert!(write_out_guarded(Some(&sub), "new", FORCE).is_err());
        assert_eq!(dir.entries(), ["a.asset", "sub"]);
    }
}
