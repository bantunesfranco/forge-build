//! Copying what `forge install` planned (design, "Output"): the files and
//! headers are copied, the `.pc` files written, one line each is printed. A
//! plan is made by hand here, so no compiler is needed.
use std::{
    fs,
    path::{Path, PathBuf},
};

use forge_build::install::{
    InstallError, InstallFile, InstallLibrary, InstallPlan, LibraryKind, install_files,
};

fn file(source: &Path, root: &Path, relative: &str, executable: bool) -> InstallFile {
    let relative: PathBuf = relative.split('/').collect();
    InstallFile {
        source: source.to_path_buf(),
        dest: root.join(&relative),
        relative,
        executable,
    }
}

fn library(root: &Path, name: &str) -> InstallLibrary {
    let pc_relative: PathBuf = ["lib", "pkgconfig", &format!("{name}.pc")].iter().collect();
    InstallLibrary {
        unit: 0,
        name: name.to_string(),
        output: name.to_string(),
        kind: LibraryKind::Static,
        pc_path: root.join(&pc_relative),
        pc_relative,
        requires: Vec::new(),
        folded: Vec::new(),
        header_dirs: Vec::new(),
    }
}

fn plan(root: &Path, files: Vec<InstallFile>, headers: Vec<InstallFile>) -> InstallPlan {
    InstallPlan {
        prefix: PathBuf::from("/opt/t"),
        destdir: None,
        files,
        headers,
        libraries: vec![library(root, "util")],
    }
}

fn run(plan: &InstallPlan, pcs: &[(PathBuf, String)]) -> (Result<(), InstallError>, String) {
    let mut out = Vec::new();
    let result = install_files(plan, pcs, &mut out);
    (result, String::from_utf8(out).unwrap())
}

#[test]
fn files_headers_and_pc_files_are_written_and_listed() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("app"), "program").unwrap();
    fs::write(src.join("libutil.a"), "archive").unwrap();
    fs::write(src.join("util.hpp"), "header").unwrap();
    let root = t.path().join("prefix");

    let p = plan(
        &root,
        vec![
            file(&src.join("app"), &root, "bin/app", true),
            file(&src.join("libutil.a"), &root, "lib/libutil.a", false),
        ],
        vec![file(
            &src.join("util.hpp"),
            &root,
            "include/sub/util.hpp",
            false,
        )],
    );
    let pcs = vec![(p.libraries[0].pc_path.clone(), "Name: util\n".to_string())];
    let (result, printed) = run(&p, &pcs);
    result.unwrap();

    assert_eq!(fs::read_to_string(root.join("bin/app")).unwrap(), "program");
    assert_eq!(
        fs::read_to_string(root.join("lib/libutil.a")).unwrap(),
        "archive"
    );
    assert_eq!(
        fs::read_to_string(root.join("include/sub/util.hpp")).unwrap(),
        "header"
    );
    assert_eq!(
        fs::read_to_string(root.join("lib/pkgconfig/util.pc")).unwrap(),
        "Name: util\n"
    );
    assert_eq!(
        printed,
        "Installing bin/app\nInstalling lib/libutil.a\nInstalling include/sub/util.hpp\n\
         Installing lib/pkgconfig/util.pc\n"
    );
}

#[cfg(unix)]
#[test]
fn the_executable_bit_is_set_for_programs_only() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("app");
    fs::write(&src, "x").unwrap();
    let data = t.path().join("data.h");
    fs::write(&data, "x").unwrap();
    // A source with odd permissions: the result does not depend on them.
    fs::set_permissions(&src, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
    let root = t.path().join("prefix");
    let p = plan(
        &root,
        vec![file(&src, &root, "bin/app", true)],
        vec![file(&data, &root, "include/data.h", false)],
    );
    let (result, _) = run(&p, &[]);
    result.unwrap();
    let mode = |rel: &str| fs::metadata(root.join(rel)).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode("bin/app"), 0o755);
    assert_eq!(mode("include/data.h"), 0o644);
}

#[test]
fn existing_files_are_overwritten() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("a.h");
    fs::write(&src, "new").unwrap();
    let root = t.path().join("prefix");
    fs::create_dir_all(root.join("include")).unwrap();
    fs::write(root.join("include/a.h"), "old and longer").unwrap();
    let p = plan(&root, vec![], vec![file(&src, &root, "include/a.h", false)]);
    run(&p, &[]).0.unwrap();
    assert_eq!(fs::read_to_string(root.join("include/a.h")).unwrap(), "new");
    // and again: installing twice is fine
    run(&p, &[]).0.unwrap();
}

#[cfg(unix)]
#[test]
fn a_symlinked_header_installs_the_content_of_its_target() {
    let t = tempfile::tempdir().unwrap();
    let real = t.path().join("real.h");
    fs::write(&real, "content").unwrap();
    let link = t.path().join("link.h");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let root = t.path().join("prefix");
    let p = plan(
        &root,
        vec![],
        vec![file(&link, &root, "include/link.h", false)],
    );
    run(&p, &[]).0.unwrap();
    let installed = root.join("include/link.h");
    assert!(!fs::symlink_metadata(&installed).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(&installed).unwrap(), "content");
}

#[test]
fn a_file_that_cannot_be_copied_is_an_error_and_earlier_files_stay() {
    let t = tempfile::tempdir().unwrap();
    let good = t.path().join("good.h");
    fs::write(&good, "g").unwrap();
    let root = t.path().join("prefix");
    let missing = t.path().join("missing.h");
    let p = plan(
        &root,
        vec![],
        vec![
            file(&good, &root, "include/good.h", false),
            file(&missing, &root, "include/missing.h", false),
            file(&good, &root, "include/later.h", false),
        ],
    );
    let (result, printed) = run(&p, &[]);
    let e = result.unwrap_err().to_string();
    assert!(e.contains("missing.h"), "{e}");
    assert!(root.join("include/good.h").is_file());
    assert!(!root.join("include/later.h").exists());
    assert_eq!(printed, "Installing include/good.h\n");
}

#[test]
fn a_file_that_cannot_be_written_names_the_file() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("a.h");
    fs::write(&src, "x").unwrap();
    let root = t.path().join("prefix");
    // `include` is a file, so nothing can be written below it
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("include"), "in the way").unwrap();
    let p = plan(&root, vec![], vec![file(&src, &root, "include/a.h", false)]);
    let e = run(&p, &[]).0.unwrap_err().to_string();
    assert!(e.contains("a.h"), "{e}");

    let p = plan(&root, vec![], vec![]);
    let pcs = vec![(root.join("include/x.pc"), "Name: x\n".to_string())];
    let e = run(&p, &pcs).0.unwrap_err().to_string();
    assert!(e.contains("x.pc"), "{e}");
}
