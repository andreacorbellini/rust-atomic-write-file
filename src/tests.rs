#![allow(clippy::print_stderr)]
#![allow(clippy::print_stdout)]

use crate::AtomicWriteFile;
use crate::CommitOptions;
use std::fs;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::panic;
use std::path::Path;
use std::path::PathBuf;

fn test_directory() -> PathBuf {
    let path = option_env!("TEST_DIR").unwrap_or("target/test-files");
    println!("using test directory: {path:?}");
    fs::create_dir_all(path)
        .unwrap_or_else(|err| panic!("failed to create test directory {path:?}: {err}"));
    path.into()
}

fn test_file<P: AsRef<Path>>(name: P) -> PathBuf {
    let mut path = test_directory();
    path.push(name);
    match fs::remove_file(&path) {
        Ok(()) => (),
        Err(ref err) if err.kind() == ErrorKind::NotFound => (),
        Err(ref err) => panic!("failed to remove test file {path:?}: {err}"),
    }
    path
}

fn list_temporary_files<P: AsRef<Path>>(path: P) -> impl Iterator<Item = PathBuf> {
    let path = path.as_ref();
    let dir_path = path.parent().unwrap();
    let file_name = path.file_name().unwrap();

    let mut prefix = String::new();
    prefix.push('.');
    prefix.push_str(file_name.to_str().unwrap());
    prefix.push('.');

    let entries = fs::read_dir(dir_path).unwrap_or_else(|err| {
        panic!("failed to list contents of test directory {dir_path:?}: {err}")
    });

    entries.filter_map(move |entry| {
        let entry_path = entry.unwrap().path();
        let entry_name = entry_path.file_name().unwrap();
        if entry_name.to_string_lossy().starts_with(&prefix) {
            Some(PathBuf::from(entry_name))
        } else {
            None
        }
    })
}

fn verify_temporary_file_name<P1: AsRef<Path>, P2: AsRef<Path>>(
    dst_file_name: P1,
    temp_file_name: P2,
) {
    let dst_file_name = dst_file_name.as_ref().to_string_lossy().to_string();
    let temp_file_name = temp_file_name.as_ref().to_string_lossy().to_string();
    let prefix = format!(".{dst_file_name}.");
    assert!(
        temp_file_name.is_ascii()
            && temp_file_name.starts_with(&prefix)
            && temp_file_name.len() == prefix.len() + 6,
        "invalid temporary file name: {temp_file_name:?}"
    );
}

fn verify_no_leftovers<P: AsRef<Path>>(path: P) {
    let leftovers = list_temporary_files(path).collect::<Vec<PathBuf>>();
    if !leftovers.is_empty() {
        panic!("found leftover files: {leftovers:?}");
    }
}

#[test]
fn create_new() -> Result<()> {
    let path = test_file("new");
    assert!(!path.exists());

    let mut file = AtomicWriteFile::open(&path)?;
    assert!(!path.exists());

    file.write_all(b"hello ")?;
    assert!(!path.exists());
    file.flush()?;
    assert!(!path.exists());
    file.write_all(b"world\n")?;
    assert!(!path.exists());
    file.flush()?;
    assert!(!path.exists());

    file.commit()?;

    assert!(path.exists());
    assert_eq!(fs::read(&path)?, b"hello world\n");

    verify_no_leftovers(path);

    Ok(())
}

#[test]
fn overwrite_existing() -> Result<()> {
    let path = test_file("existing");
    fs::write(&path, b"initial contents\n")?;
    assert_eq!(fs::read(&path)?, b"initial contents\n");

    let mut file = AtomicWriteFile::open(&path)?;
    assert_eq!(fs::read(&path)?, b"initial contents\n");

    file.write_all(b"hello ")?;
    assert_eq!(fs::read(&path)?, b"initial contents\n");
    file.flush()?;
    assert_eq!(fs::read(&path)?, b"initial contents\n");
    file.write_all(b"world\n")?;
    assert_eq!(fs::read(&path)?, b"initial contents\n");
    file.flush()?;
    assert_eq!(fs::read(&path)?, b"initial contents\n");

    file.commit()?;

    assert_eq!(fs::read(&path)?, b"hello world\n");

    verify_no_leftovers(path);

    Ok(())
}

#[test]
fn concurrency() -> Result<()> {
    let path = test_file("concurrency");
    fs::write(&path, b"initial contents\n")?;
    assert_eq!(fs::read(&path)?, b"initial contents\n");

    let mut file1 = AtomicWriteFile::options().read(true).open(&path)?;
    let mut file2 = AtomicWriteFile::options().read(true).open(&path)?;
    assert_eq!(fs::read(&path)?, b"initial contents\n");

    file1.write_all(b"contents written to file1\n")?;
    file1.flush()?;
    assert_eq!(fs::read(&path)?, b"initial contents\n");

    file2.write_all(b"contents written to file2\n")?;
    file2.flush()?;
    assert_eq!(fs::read(&path)?, b"initial contents\n");

    // verify that the two atomic files are not conflicting with each other (i.e. that they are
    // writing to distinct temporary files)
    fn rewind_and_read(file: &mut AtomicWriteFile) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        file.seek(SeekFrom::Start(0))?;
        file.read_to_end(&mut buf)?;
        Ok(buf)
    }
    assert_eq!(rewind_and_read(&mut file1)?, b"contents written to file1\n");
    assert_eq!(rewind_and_read(&mut file2)?, b"contents written to file2\n");

    Ok(())
}

#[test]
fn noclobber_create_new() -> Result<()> {
    let path = test_file("noclobber-new");
    assert!(!path.exists());

    let mut file = AtomicWriteFile::open(&path)?;
    file.write_all(b"hello world\n")?;
    assert!(!path.exists());

    file.commit_with(CommitOptions::NOCLOBBER)?;

    assert_eq!(fs::read(&path)?, b"hello world\n");

    verify_no_leftovers(path);

    Ok(())
}

#[test]
fn noclobber_existing() -> Result<()> {
    let path = test_file("noclobber-existing");
    fs::write(&path, b"initial contents\n")?;
    assert_eq!(fs::read(&path)?, b"initial contents\n");

    let mut file = AtomicWriteFile::open(&path)?;
    file.write_all(b"hello world\n")?;

    let err = file
        .commit_with(CommitOptions::NOCLOBBER)
        .expect_err("commit replaced an existing file");
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);

    assert_eq!(fs::read(&path)?, b"initial contents\n");

    verify_no_leftovers(path);

    Ok(())
}

#[test]
fn noclobber_concurrency() -> Result<()> {
    let path = test_file("noclobber-concurrency");

    let mut file1 = AtomicWriteFile::open(&path)?;
    let mut file2 = AtomicWriteFile::open(&path)?;

    file1.write_all(b"contents written to file1\n")?;
    file2.write_all(b"contents written to file2\n")?;
    assert!(!path.exists());

    file1.commit_with(CommitOptions::NOCLOBBER)?;

    // verify that the second commit does not replace the file created by the first one
    let err = file2
        .commit_with(CommitOptions::NOCLOBBER)
        .expect_err("commit replaced an existing file");
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);

    assert_eq!(fs::read(&path)?, b"contents written to file1\n");

    verify_no_leftovers(path);

    Ok(())
}

#[test]
fn no_change_on_panic() -> Result<()> {
    let path = test_file("panic");
    fs::write(&path, b"initial contents\n")?;
    assert_eq!(fs::read(&path)?, b"initial contents\n");

    fn faulty_writer<W: Write>(mut w: W) -> Result<()> {
        w.write_all(b"new contents\n")?;
        panic!("uh oh");
    }

    let file = AtomicWriteFile::open(&path)?;
    let result = panic::catch_unwind(move || faulty_writer(file));
    assert!(result.is_err());
    assert_eq!(fs::read(&path)?, b"initial contents\n");

    verify_no_leftovers(path);

    Ok(())
}

#[test]
#[cfg(all(target_os = "linux", feature = "unnamed-tmpfile"))]
fn creates_unnamed_temporary_files_if_supported() -> Result<()> {
    let path = test_file("foo");
    let file = AtomicWriteFile::open(&path)?;

    if option_env!("TEST_DIR_SUPPORTS_UNNAMED")
        .unwrap_or("true")
        .parse()
        .unwrap_or(true)
    {
        assert_eq!(
            list_temporary_files(path).next(),
            None,
            "expected no temporary files"
        );
    } else {
        let temp_file_name = list_temporary_files(path)
            .next()
            .expect("no temporary files found");
        verify_temporary_file_name("foo", temp_file_name);
    }

    file.commit()
}

#[test]
#[cfg(not(all(target_os = "linux", feature = "unnamed-tmpfile")))]
fn creates_named_temporary_files() -> Result<()> {
    let path = test_file("foo");
    let file = AtomicWriteFile::open(&path)?;
    let temp_file_name = list_temporary_files(path)
        .next()
        .expect("no temporary files found");
    verify_temporary_file_name("foo", temp_file_name);
    file.commit()
}

#[test]
#[cfg(unix)]
fn supports_directory_fd() -> Result<()> {
    use std::os::fd::AsFd;
    use std::os::fd::AsRawFd;

    let path = test_file("foo");
    let file = AtomicWriteFile::open(path)?;
    let dir = file.directory().expect("no directory descriptor returned");
    assert_eq!(dir.as_fd().as_raw_fd(), dir.as_raw_fd());
    // Try to do an operation with the file descriptor to ensure it's valid
    dir.as_fd()
        .try_clone_to_owned()
        .expect("duplicating directory file descriptor failed");
    Ok(())
}

#[test]
#[cfg(not(unix))]
fn doesnt_support_directory_fd() -> Result<()> {
    let path = test_file("foo");
    let file = AtomicWriteFile::open(path)?;
    assert!(
        file.directory().is_none(),
        "directory descriptor returned, expected none"
    );
    Ok(())
}
