use camino::Utf8Path;
use camino::Utf8PathBuf;
use std::io::ErrorKind;

#[derive(thiserror::Error, Debug)]
pub(crate) enum OutputFileError {
    #[error("Invalid file name {name:?}: {reason}")]
    InvalidName { name: String, reason: &'static str },

    #[error("Cannot write to {path}: {reason}")]
    UnsafePath {
        path: Utf8PathBuf,
        reason: &'static str,
    },

    #[error("Cannot create directory {path}: {error}")]
    CannotCreateDirectory {
        path: Utf8PathBuf,
        error: std::io::Error,
    },

    #[error("Cannot access {path}: {error}")]
    CannotAccess {
        path: Utf8PathBuf,
        error: std::io::Error,
    },
}

/// Checks that a file name provided by a message is a relative path which cannot escape
/// the output directory, returning the segments of that path
pub(crate) fn file_name_segments(name: &str) -> Result<Vec<&str>, OutputFileError> {
    let invalid = |reason| OutputFileError::InvalidName {
        name: name.to_string(),
        reason,
    };
    if name.is_empty() {
        return Err(invalid("the name is empty"));
    }
    if name.starts_with('/') {
        return Err(invalid("absolute paths are not allowed"));
    }
    if name.chars().any(|c| c == '\\' || c.is_control()) {
        return Err(invalid("backslash and control characters are not allowed"));
    }
    let segments: Vec<&str> = name.split('/').collect();
    if segments
        .iter()
        .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
    {
        return Err(invalid("empty, '.' and '..' path segments are not allowed"));
    }
    Ok(segments)
}

/// Returns the path of the file named by a message within an output directory,
/// creating the sub-directories of that path if needed.
///
/// The output directory is defined by the flow definition and is trusted.
/// However, symbolic links below that directory are rejected,
/// so a message cannot be written outside of the directory.
///
/// The path is checked before the file is written, not while it is written:
/// a concurrent process able to write into the directory could still replace
/// a checked sub-directory or file with a symbolic link in between.
pub(crate) async fn prepare_output_file(
    dir: &Utf8Path,
    name: &str,
) -> Result<Utf8PathBuf, OutputFileError> {
    let segments = file_name_segments(name)?;
    let Some((file_name, parents)) = segments.split_last() else {
        unreachable!("splitting a string returns at least one segment")
    };

    let mut path = dir.to_path_buf();
    for segment in parents {
        path.push(segment);
        match entry_kind(&path).await? {
            EntryKind::Directory => {}
            EntryKind::Missing => tokio::fs::create_dir(&path).await.map_err(|error| {
                OutputFileError::CannotCreateDirectory {
                    path: path.clone(),
                    error,
                }
            })?,
            EntryKind::RegularFile | EntryKind::Other => {
                return Err(OutputFileError::UnsafePath {
                    path,
                    reason: "not a directory",
                })
            }
        }
    }

    path.push(file_name);
    check_output_file(&path).await?;
    Ok(path)
}

/// Checks that a file can be replaced by an output: it is either missing or a regular file.
///
/// A symbolic link is rejected rather than followed,
/// so the file which is written is the one named by the flow.
pub(crate) async fn check_output_file(path: &Utf8Path) -> Result<(), OutputFileError> {
    match entry_kind(path).await? {
        EntryKind::Missing | EntryKind::RegularFile => Ok(()),
        EntryKind::Directory | EntryKind::Other => Err(OutputFileError::UnsafePath {
            path: path.to_owned(),
            reason: "not a regular file",
        }),
    }
}

/// The kind of file system entry found at a path, symbolic links excluded
enum EntryKind {
    Missing,
    Directory,
    RegularFile,
    Other,
}

/// Returns the kind of entry at a path, without following symbolic links which are rejected
async fn entry_kind(path: &Utf8Path) -> Result<EntryKind, OutputFileError> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.is_symlink() => Err(OutputFileError::UnsafePath {
            path: path.to_owned(),
            reason: "symbolic links are not allowed",
        }),
        Ok(metadata) if metadata.is_dir() => Ok(EntryKind::Directory),
        Ok(metadata) if metadata.is_file() => Ok(EntryKind::RegularFile),
        Ok(_) => Ok(EntryKind::Other),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(EntryKind::Missing),
        Err(error) => Err(OutputFileError::CannotAccess {
            path: path.to_owned(),
            error,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_matches::assert_matches;
    use tedge_test_utils::fs::TempTedgeDir;
    use test_case::test_case;

    #[test_case("data.parquet")]
    #[test_case("date=2026-09-14/data.parquet")]
    #[test_case("a/b/c.bin")]
    #[test_case("..hidden")]
    #[test_case("file..name")]
    fn accepts_relative_file_names(name: &str) {
        assert!(file_name_segments(name).is_ok(), "{name:?} should be valid");
    }

    #[test_case(""; "empty")]
    #[test_case("."; "current dir")]
    #[test_case(".."; "parent dir")]
    #[test_case("/etc/passwd"; "absolute")]
    #[test_case("../escaped"; "leading parent")]
    #[test_case("a/../../escaped"; "nested parent")]
    #[test_case("a/.."; "trailing parent")]
    #[test_case("./a"; "leading current dir")]
    #[test_case("a//b"; "empty segment")]
    #[test_case("a/"; "trailing slash")]
    #[test_case("a\\..\\b"; "backslash")]
    #[test_case("a\0b"; "nul")]
    #[test_case("a\nfake log line"; "newline")]
    fn rejects_file_names_escaping_the_directory(name: &str) {
        assert_matches!(
            file_name_segments(name),
            Err(OutputFileError::InvalidName { .. }),
            "{name:?} should be rejected"
        );
    }

    #[tokio::test]
    async fn creates_sub_directories() {
        let dir = TempTedgeDir::new();
        let root = dir.path();

        let path = prepare_output_file(root, "a/b/c.bin").await.unwrap();

        assert_eq!(path, root.join("a/b/c.bin"));
        assert!(root.join("a/b").is_dir());
        assert!(!path.exists(), "the file itself is not created");
    }

    #[tokio::test]
    async fn rejects_a_file_in_place_of_a_directory() {
        let dir = TempTedgeDir::new();
        let root = dir.path();
        std::fs::write(root.join("a"), "").unwrap();

        let result = prepare_output_file(root, "a/b.bin").await;

        assert_matches!(result, Err(OutputFileError::UnsafePath { .. }));
    }

    #[tokio::test]
    async fn accepts_an_existing_regular_file() {
        let dir = TempTedgeDir::new();
        let root = dir.path();
        std::fs::write(root.join("file.bin"), "").unwrap();

        let path = prepare_output_file(root, "file.bin").await.unwrap();

        assert_eq!(path, root.join("file.bin"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_special_files() {
        let dir = TempTedgeDir::new();
        let root = dir.path();
        let status = std::process::Command::new("mkfifo")
            .arg(root.join("fifo"))
            .status()
            .unwrap();
        assert!(status.success());

        let result = prepare_output_file(root, "fifo").await;

        assert_matches!(result, Err(OutputFileError::UnsafePath { .. }));
    }

    #[tokio::test]
    async fn rejects_an_existing_directory_as_the_file() {
        let dir = TempTedgeDir::new();
        let root = dir.path();
        std::fs::create_dir(root.join("a")).unwrap();

        let result = prepare_output_file(root, "a").await;

        assert_matches!(result, Err(OutputFileError::UnsafePath { .. }));
    }

    #[cfg(unix)]
    #[test_case("link/file.bin"; "file in linked directory")]
    #[test_case("link/sub/file.bin"; "sub-directory of linked directory")]
    #[tokio::test]
    async fn rejects_symbolic_links_to_directories(name: &str) {
        let dir = TempTedgeDir::new();
        let outside = TempTedgeDir::new();
        let root = dir.path();
        std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();

        let result = prepare_output_file(root, name).await;

        assert_matches!(result, Err(OutputFileError::UnsafePath { .. }));
        assert!(!outside.path().join("sub").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symbolic_links_to_files() {
        let dir = TempTedgeDir::new();
        let outside = TempTedgeDir::new();
        let root = dir.path();
        std::os::unix::fs::symlink(outside.path().join("target"), root.join("file.bin")).unwrap();

        let result = prepare_output_file(root, "file.bin").await;

        assert_matches!(result, Err(OutputFileError::UnsafePath { .. }));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_file_cannot_be_a_symbolic_link() {
        let dir = TempTedgeDir::new();
        let target = dir.path().join("target.bin");
        let link = dir.path().join("link.bin");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert_matches!(
            check_output_file(&link).await,
            Err(OutputFileError::UnsafePath { .. })
        );
        assert_matches!(check_output_file(&target).await, Ok(()));
    }
}
