//! An update end to end, with this build as the new version and a server on
//! this computer as GitHub.
#![cfg(any(windows, target_os = "macos"))]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use media_ferry::update::{install, Release, Source, CANCELLED, CURRENT};
use sha2::{Digest, Sha256};

const NEW: &str = env!("CARGO_BIN_EXE_media-ferry");
#[cfg(windows)]
const NAMES: (&str, &str) = ("media-ferry.exe", "media-ferry-windows-x64.zip");
#[cfg(not(windows))]
const NAMES: (&str, &str) = ("media-ferry", "media-ferry-macos.tar.gz");

/// Serves `sums` and `archive`, saying the archive is `length` bytes.
fn serve(sums: String, archive: Vec<u8>, length: usize) -> Source {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let asked = lines.next().unwrap().unwrap();
            while lines.next().is_some_and(|l| !l.unwrap().is_empty()) {}
            assert!(asked.contains(&format!("/v{CURRENT}/")), "{asked}");
            let (body, length) = match asked.contains("SHA256SUMS.txt") {
                true => (sums.as_bytes(), sums.len()),
                false => (&archive[..], length),
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
        }
    });
    Source::on_this_computer(&base)
}

fn packed(tmp: &Path) -> Vec<u8> {
    let from = tmp.join("release");
    fs::create_dir(&from).unwrap();
    fs::copy(NEW, from.join(NAMES.0)).unwrap();
    for paper in ["COPYING", "THIRD-PARTY-NOTICES.txt"] {
        fs::write(from.join(paper), "new").unwrap();
    }
    let files = [NAMES.0, "COPYING", "THIRD-PARTY-NOTICES.txt"];
    let to = tmp.join(NAMES.1);
    if cfg!(windows) {
        let mut zip = zip::ZipWriter::new(fs::File::create(&to).unwrap());
        for name in files {
            zip.start_file(name, zip::write::FileOptions::default()).unwrap();
            zip.write_all(&fs::read(from.join(name)).unwrap()).unwrap();
        }
        zip.finish().unwrap();
    } else {
        let mut tar = Command::new("/usr/bin/tar");
        tar.arg("-czf").arg(&to).arg("-C").arg(&from).args(files);
        assert!(tar.status().unwrap().success());
    }
    fs::read(to).unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn an_update_goes_in_whole_or_not_at_all() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = packed(tmp.path());
    let program = tmp.path().join("app");
    fs::create_dir(&program).unwrap();
    let exe = program.join(NAMES.0);
    // on Windows the program being replaced is running, as it will be
    #[cfg(windows)]
    let mut running = {
        let ping = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32\\ping.exe");
        fs::copy(ping, &exe).unwrap();
        let mut run = Command::new(&exe);
        run.args(["-n", "120", "127.0.0.1"]);
        run.stdout(std::process::Stdio::null()).spawn().unwrap()
    };
    #[cfg(not(windows))]
    fs::write(&exe, "the old one").unwrap();
    let before = fs::read(&exe).unwrap();

    let sums = format!("{}  {}\n", hex::encode(Sha256::digest(&archive)), NAMES.1);
    let wrong = format!("{}  {}\n", "0".repeat(64), NAMES.1);
    let release = Release {
        version: CURRENT.into(),
        ..Release::default()
    };
    let go = AtomicBool::new(false);
    let mut quiet = |_: &str, _: u64, _: u64| {};
    let whole = archive.len();
    let cut = archive[..whole / 2].to_vec();
    for (sums, archive, why) in [
        (wrong, archive.clone(), "damaged"),
        ("nothing".into(), archive.clone(), "does not list"),
        // the connection drops half way
        (sums.clone(), cut, ""),
    ] {
        let source = serve(sums, archive, whole);
        let failed = install(&source, &release, &program, &go, &mut quiet).unwrap_err();
        assert!(failed.contains(why), "{failed}");
        assert_eq!(fs::read(&exe).unwrap(), before);
        assert_eq!(names(&program), [NAMES.0], "nothing is left behind");
    }

    let source = serve(sums, archive, whole);
    // esc, after the first part has come
    let stop = AtomicBool::new(false);
    let mut press = |_: &str, done: u64, _: u64| stop.store(done > 0, Ordering::Relaxed);
    let stopped = install(&source, &release, &program, &stop, &mut press);
    assert_eq!(stopped, Err(CANCELLED.into()));
    assert_eq!(names(&program), [NAMES.0]);

    let mut seen = 0;
    let mut count = |_: &str, done: u64, total: u64| {
        assert!(done <= total);
        seen = seen.max(done);
    };
    install(&source, &release, &program, &go, &mut count).unwrap();
    assert_eq!(seen, whole as u64);
    assert_eq!(fs::read(&exe).unwrap(), fs::read(NEW).unwrap());
    assert_eq!(fs::read(program.join("media-ferry.old")).unwrap(), before);
    assert_eq!(names(&program).len(), 4);
    let said = Command::new(&exe).arg("--version").output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&said.stdout).trim(),
        format!("media-ferry {CURRENT}")
    );
    #[cfg(windows)]
    {
        running.kill().unwrap();
        running.wait().unwrap();
    }
}
