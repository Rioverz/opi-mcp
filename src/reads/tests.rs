use std::fs;
use std::path::{Path, PathBuf};

use opi_protocol::ImageFormat;
use tempfile::TempDir;

use super::*;

const ELF: FileKind = FileKind::Image(ImageFormat::Elf);
const HEX: FileKind = FileKind::Image(ImageFormat::Hex);
const RAW: FileKind = FileKind::Image(ImageFormat::Raw);
const SMALL_LIMIT: u64 = 16;

/// One allowed folder and one the server is not given, both empty
struct Fixture {
    inside: TempDir,
    outside: TempDir,
    folders: ReadFolders,
}

fn folders() -> Fixture {
    let inside = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let folders = ReadFolders::resolve(&[inside.path().to_path_buf()]).unwrap();
    Fixture {
        inside,
        outside,
        folders,
    }
}

fn write(folder: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = folder.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn refusal(folders: &ReadFolders) -> String {
    format!(
        "not a file inside the folders this server may read ({})",
        folders.describe()
    )
}

#[test]
fn a_file_inside_a_folder_is_read() {
    let f = folders();
    let path = write(f.inside.path(), "fw.bin", b"image");
    assert_eq!(f.folders.read_blocking(text(&path), RAW).unwrap(), b"image");
}

#[test]
fn a_file_in_a_nested_folder_inside_is_read() {
    let f = folders();
    fs::create_dir(f.inside.path().join("build")).unwrap();
    let path = write(&f.inside.path().join("build"), "fw.bin", b"image");
    assert_eq!(f.folders.read_blocking(text(&path), RAW).unwrap(), b"image");
}

#[test]
fn outside_dot_dot_missing_and_folder_paths_get_one_refusal() {
    let f = folders();
    let outside = write(f.outside.path(), "key.bin", b"secret");
    let name = f.outside.path().file_name().unwrap().to_str().unwrap();
    let dot_dot = format!("{}/../{name}/key.bin", text(f.inside.path()));
    let missing_outside = f.outside.path().join("gone.bin");
    let missing_inside = f.inside.path().join("gone.bin");
    let expected = refusal(&f.folders);
    for path in [
        text(&outside),
        dot_dot.as_str(),
        text(&missing_outside),
        text(&missing_inside),
        text(f.inside.path()),
    ] {
        let error = f.folders.read_blocking(path, RAW).unwrap_err();
        assert!(
            matches!(error, ReadError::NotAllowed { .. }),
            "{path}: {error:?}"
        );
        assert_eq!(error.name(), "not_allowed");
        assert_eq!(error.to_string(), expected, "{path}");
        assert!(!error.to_string().contains("key.bin"));
        assert!(!error.to_string().contains("gone.bin"));
    }
}

#[test]
fn a_sibling_folder_that_shares_the_name_as_a_prefix_is_outside() {
    let root = tempfile::tempdir().unwrap();
    let allowed = root.path().join("out");
    let sibling = root.path().join("outside");
    fs::create_dir(&allowed).unwrap();
    fs::create_dir(&sibling).unwrap();
    let path = write(&sibling, "key.bin", b"secret");
    let folders = ReadFolders::resolve(&[allowed]).unwrap();
    let error = folders.read_blocking(text(&path), RAW).unwrap_err();
    assert!(matches!(error, ReadError::NotAllowed { .. }), "{error:?}");
}

#[test]
fn any_of_several_folders_allows_a_file() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let folders = ReadFolders::resolve(&[a.path().to_path_buf(), b.path().to_path_buf()]).unwrap();
    let path = write(b.path(), "fw.bin", b"image");
    assert_eq!(folders.read_blocking(text(&path), RAW).unwrap(), b"image");
    assert_eq!(
        folders.describe(),
        format!(
            "{}, {}",
            fs::canonicalize(a.path()).unwrap().display(),
            fs::canonicalize(b.path()).unwrap().display()
        )
    );
}

#[test]
fn no_folder_refuses_every_path_and_names_the_flag() {
    let inside = tempfile::tempdir().unwrap();
    let path = write(inside.path(), "fw.bin", b"image");
    let folders = ReadFolders::resolve(&[]).unwrap();
    let error = folders.read_blocking(text(&path), RAW).unwrap_err();
    assert_eq!(
        error.to_string(),
        "not a file inside the folders this server may read \
         (none; start the server with --allow-read <folder>)"
    );
}

#[cfg(unix)]
#[test]
fn a_link_inside_that_points_outside_is_refused() {
    let f = folders();
    let target = write(f.outside.path(), "key.bin", b"secret");
    let link = f.inside.path().join("fw.bin");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let error = f.folders.read_blocking(text(&link), RAW).unwrap_err();
    assert_eq!(error.to_string(), refusal(&f.folders));
}

#[test]
fn the_bound_passes_exactly_the_limit_and_refuses_one_byte_more() {
    let f = folders();
    let limit = usize::try_from(SMALL_LIMIT).unwrap();
    let at = write(f.inside.path(), "at.bin", &vec![0; limit]);
    let over = write(f.inside.path(), "over.bin", &vec![0; limit + 1]);
    assert_eq!(
        read_limited(&f.folders, text(&at), RAW, SMALL_LIMIT)
            .unwrap()
            .len(),
        limit
    );
    let error = read_limited(&f.folders, text(&over), RAW, SMALL_LIMIT).unwrap_err();
    assert!(
        matches!(error, ReadError::TooLarge { size: Some(size), limit } if size == SMALL_LIMIT + 1 && limit == SMALL_LIMIT),
        "{error:?}"
    );
    assert_eq!(error.name(), "too_large");
    assert_eq!(
        error.to_string(),
        "the file is 17 bytes, over the 16-byte limit"
    );
}

#[test]
fn each_kind_owns_its_limit() {
    assert_eq!(MAX_IMAGE_FILE_BYTES, 64 * 1024 * 1024);
    assert_eq!(MAX_ELF_FILE_BYTES, 256 * 1024 * 1024);
    for format in [ImageFormat::Elf, ImageFormat::Hex, ImageFormat::Raw] {
        assert_eq!(FileKind::Image(format).limit(), MAX_IMAGE_FILE_BYTES);
    }
    assert_eq!(FileKind::SymbolElf.limit(), MAX_ELF_FILE_BYTES);
}

#[test]
fn an_elf_image_needs_the_magic_at_the_start() {
    let f = folders();
    let good = write(f.inside.path(), "fw.elf", b"\x7fELF\x01\x01");
    let late = write(f.inside.path(), "late.elf", b" \x7fELF");
    let swapped = write(f.inside.path(), "swapped.elf", b"ELF\x7f");
    assert!(f.folders.read_blocking(text(&good), ELF).is_ok());
    for path in [&late, &swapped] {
        let error = f.folders.read_blocking(text(path), ELF).unwrap_err();
        assert!(
            matches!(error, ReadError::WrongKind(ImageFormat::Elf)),
            "{error:?}"
        );
        assert_eq!(
            error.to_string(),
            "not an elf image: it does not start with the ELF magic"
        );
    }
}

#[test]
fn a_hex_image_needs_a_colon_as_its_first_character_that_is_not_white_space() {
    let f = folders();
    let plain = write(f.inside.path(), "a.hex", b":10000000");
    let spaced = write(f.inside.path(), "b.hex", b" \t\r\n:10000000");
    let other = write(f.inside.path(), "c.hex", b"x:10000000");
    let blank = write(f.inside.path(), "d.hex", b"  \n");
    assert!(f.folders.read_blocking(text(&plain), HEX).is_ok());
    assert!(f.folders.read_blocking(text(&spaced), HEX).is_ok());
    for path in [&other, &blank] {
        let error = f.folders.read_blocking(text(path), HEX).unwrap_err();
        assert!(
            matches!(error, ReadError::WrongKind(ImageFormat::Hex)),
            "{error:?}"
        );
        assert_eq!(
            error.to_string(),
            "not a hex image: its first character that is not white space is not ':'"
        );
    }
}

#[test]
fn a_raw_image_needs_a_bin_name_in_any_case() {
    let f = folders();
    for name in ["fw.bin", "FW.BIN", "fw.Bin"] {
        let path = write(f.inside.path(), name, b"any bytes");
        assert!(f.folders.read_blocking(text(&path), RAW).is_ok(), "{name}");
    }
    for name in ["fw.img", "fw.bin.txt", "bin", "fwbin"] {
        let path = write(f.inside.path(), name, b"any bytes");
        let error = f.folders.read_blocking(text(&path), RAW).unwrap_err();
        assert!(
            matches!(error, ReadError::WrongKind(ImageFormat::Raw)),
            "{name}: {error:?}"
        );
        assert_eq!(error.to_string(), "a raw image must be a file named .bin");
    }
}

#[test]
fn a_symbol_file_has_no_kind_rule() {
    let f = folders();
    let path = write(f.inside.path(), "notes.txt", b"not an elf");
    assert_eq!(
        f.folders
            .read_blocking(text(&path), FileKind::SymbolElf)
            .unwrap(),
        b"not an elf"
    );
}

#[cfg(unix)]
#[test]
fn the_bin_rule_reads_the_resolved_name() {
    let f = folders();
    let notes = write(f.inside.path(), "notes.txt", b"secret");
    let disguised = f.inside.path().join("image.bin");
    std::os::unix::fs::symlink(&notes, &disguised).unwrap();
    let error = f.folders.read_blocking(text(&disguised), RAW).unwrap_err();
    assert!(
        matches!(error, ReadError::WrongKind(ImageFormat::Raw)),
        "{error:?}"
    );

    let image = write(f.inside.path(), "fw.bin", b"image");
    let renamed = f.inside.path().join("fw.img");
    std::os::unix::fs::symlink(&image, &renamed).unwrap();
    assert_eq!(
        f.folders.read_blocking(text(&renamed), RAW).unwrap(),
        b"image"
    );
}

#[cfg(unix)]
#[test]
fn a_file_inside_that_cannot_be_opened_gets_the_open_error() {
    let f = folders();
    let path = write(f.inside.path(), "fw.bin", b"image");
    opi_crash::test_support::set_mode(&path, 0o000).unwrap();
    if fs::File::open(&path).is_ok() {
        eprintln!("skipped: this user reads a mode 000 file (root)");
        return;
    }
    let error = f.folders.read_blocking(text(&path), RAW).unwrap_err();
    assert!(matches!(error, ReadError::Unreadable { .. }), "{error:?}");
    assert_eq!(error.name(), "unreadable_file");
    let shown = error.to_string();
    assert!(
        shown.starts_with(&format!("cannot read {}: ", text(&path))),
        "{shown}"
    );
    assert!(std::error::Error::source(&error).is_some());
}

/// A FIFO named fw.bin inside the allowed folder, no writer on it
#[cfg(unix)]
fn fifo(f: &Fixture) -> PathBuf {
    let fifo = f.inside.path().join("fw.bin");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    fifo
}

/// Script name and text of the read, failing if it outlasts the guard
#[cfg(unix)]
fn without_hanging(
    read: impl FnOnce() -> Result<Vec<u8>, ReadError> + Send + 'static,
) -> Result<(), (&'static str, String)> {
    const NO_HANG: std::time::Duration = std::time::Duration::from_secs(10);

    crate::tests::on_thread(NO_HANG, move || {
        read()
            .map(|_| ())
            .map_err(|error| (error.name(), error.to_string()))
    })
    .expect("the read waits on the FIFO")
}

#[cfg(unix)]
#[test]
fn a_fifo_inside_is_refused_without_waiting_for_a_writer() {
    let f = folders();
    let fifo = fifo(&f);
    let folders = f.folders.clone();
    let shown = without_hanging(move || read_limited(&folders, text(&fifo), RAW, SMALL_LIMIT));
    assert_eq!(shown, Err(("not_allowed", refusal(&f.folders))));
}

#[cfg(unix)]
#[test]
fn a_fifo_that_reaches_the_open_is_refused_without_waiting_for_a_writer() {
    let f = folders();
    let fifo = fifo(&f);
    let folders = f.folders.clone();
    let shown =
        without_hanging(move || read_opened(&folders, text(&fifo), &fifo, RAW, SMALL_LIMIT));
    assert_eq!(shown, Err(("not_allowed", refusal(&f.folders))));
}

#[test]
fn resolve_refuses_a_missing_folder_and_a_file() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("gone");
    let file = write(root.path(), "fw.bin", b"image");
    let error = ReadFolders::resolve(std::slice::from_ref(&missing)).unwrap_err();
    assert!(
        error.starts_with(&format!("--allow-read {}: ", missing.display())),
        "{error}"
    );
    assert_eq!(
        ReadFolders::resolve(std::slice::from_ref(&file)).unwrap_err(),
        format!("--allow-read {}: not a folder", file.display())
    );
}

#[tokio::test]
async fn every_error_has_its_script_name() {
    let stopped = tokio::task::spawn_blocking(|| panic!("the read thread stops"))
        .await
        .unwrap_err();
    let names = [
        ReadError::NotAllowed {
            folders: String::new(),
        }
        .name(),
        ReadError::TooLarge {
            size: None,
            limit: 1,
        }
        .name(),
        ReadError::Unreadable {
            path: String::new(),
            source: std::io::Error::other("x"),
        }
        .name(),
        ReadError::WrongKind(ImageFormat::Raw).name(),
        ReadError::Stopped(stopped).name(),
    ];
    assert_eq!(
        names,
        [
            "not_allowed",
            "too_large",
            "unreadable_file",
            "wrong_kind",
            "unreadable_file"
        ]
    );
    assert_eq!(
        ReadError::TooLarge {
            size: None,
            limit: 16
        }
        .to_string(),
        "the file is over the 16-byte limit"
    );
}
