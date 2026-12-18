//! Lists the ECU directory and reads each file's ECU comment in the
//! background, so the browser can search by description.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use sgbd::Kind;

#[derive(Debug, Clone)]
pub struct EcuFile {
    pub name: String,
    pub path: PathBuf,
    pub kind: Option<Kind>,
    pub comment: String,
    /// Lowercase name + comment, for filtering.
    pub haystack: String,
}

pub struct Update {
    pub index: usize,
    pub kind: Option<Kind>,
    pub comment: String,
}

pub fn list(dir: &Path) -> std::io::Result<Vec<EcuFile>> {
    let mut files: Vec<EcuFile> = std::fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            ext.eq_ignore_ascii_case("prg") || ext.eq_ignore_ascii_case("grp")
        })
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            EcuFile {
                haystack: name.to_lowercase(),
                name,
                path,
                kind: None,
                comment: String::new(),
            }
        })
        .collect();
    files.sort_by_key(|f| f.name.to_lowercase());
    Ok(files)
}

pub fn spawn(paths: Vec<PathBuf>) -> Receiver<Update> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for (index, path) in paths.iter().enumerate() {
            let (kind, comment) = match sgbd::read_summary(path) {
                Ok((kind, desc)) => (Some(kind), desc.ecu_comment()),
                Err(e) => (None, format!("<{e}>")),
            };
            if tx
                .send(Update {
                    index,
                    kind,
                    comment,
                })
                .is_err()
            {
                return;
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Duration;

    use super::*;

    /// A temp dir with one file per name. Contents are garbage: only
    /// names matter for `list`.
    fn dir_with(names: &[&str]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for n in names {
            std::fs::write(d.path().join(n), b"not an sgbd file").unwrap();
        }
        d
    }

    #[test]
    fn list_keeps_prg_and_grp_any_case_sorted_by_name() {
        let d = dir_with(&[
            "d_motor.prg",
            "Zeta.GRP",
            "alpha.PRG",
            "notes.txt",
            "x.prg.bak",
            "noext",
            "b.grp",
        ]);
        let names: Vec<String> = list(d.path())
            .unwrap()
            .into_iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(names, ["alpha.PRG", "b.grp", "d_motor.prg", "Zeta.GRP"]);
    }

    #[test]
    fn list_fills_path_haystack_and_leaves_parse_fields_empty() {
        let d = dir_with(&["Engine.PRG"]);
        let files = list(d.path()).unwrap();
        assert_eq!(files.len(), 1);
        let f = &files[0];
        assert_eq!(f.name, "Engine.PRG");
        assert_eq!(f.path, d.path().join("Engine.PRG"));
        assert_eq!(f.haystack, "engine.prg");
        assert!(f.kind.is_none());
        assert!(f.comment.is_empty());
    }

    #[test]
    fn list_empty_dir_gives_no_files() {
        let d = dir_with(&["readme.md"]);
        assert!(list(d.path()).unwrap().is_empty());
    }

    #[test]
    fn list_missing_dir_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        assert!(list(&d.path().join("no-such-dir")).is_err());
    }

    #[test]
    fn spawn_reports_each_path_then_finishes() {
        let d = dir_with(&["bad.prg", "bad2.grp"]);
        let paths = vec![
            d.path().join("bad.prg"),
            d.path().join("missing.prg"),
            d.path().join("bad2.grp"),
        ];
        let rx = spawn(paths);
        let mut got = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(10)) {
                Ok(u) => got.push(u),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!("spawn did not finish in 10 s"),
            }
        }
        assert_eq!(got.len(), 3);
        for (i, u) in got.iter().enumerate() {
            assert_eq!(u.index, i);
            // Unreadable or unparsable files: no kind, error text in <..>.
            assert!(u.kind.is_none());
            assert!(
                u.comment.starts_with('<') && u.comment.ends_with('>'),
                "{}",
                u.comment
            );
        }
    }

    #[test]
    fn spawn_with_no_paths_finishes_at_once() {
        let rx = spawn(Vec::new());
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(10)),
            Err(RecvTimeoutError::Disconnected)
        ));
    }
}
