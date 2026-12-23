//! An update end to end, with this build as the new version and a server on
//! this computer as GitHub.
#![cfg(any(windows, target_os = "macos"))]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine;
use media_ferry::update::{install, Release, Source, CANCELLED, CURRENT};
use ring::signature::{Ed25519KeyPair, KeyPair};
use sha2::{Digest, Sha256};

const NEW: &str = env!("CARGO_BIN_EXE_media-ferry");
#[cfg(windows)]
const NAMES: (&str, &str) = ("media-ferry.exe", "media-ferry-windows-x64.zip");
#[cfg(not(windows))]
const NAMES: (&str, &str) = ("media-ferry", "media-ferry-macos.tar.gz");

fn text(out: &mut Vec<u8>, part: &[u8]) {
    out.extend_from_slice(&(part.len() as u32).to_be_bytes());
    out.extend_from_slice(part);
}

/// `ssh-keygen -Y sign`, and the key as a line of a `.pub` file.
fn sign(key: &Ed25519KeyPair, message: &str) -> (String, String) {
    let base64 = |data: &[u8]| base64::engine::general_purpose::STANDARD.encode(data);
    let mut public = Vec::new();
    text(&mut public, b"ssh-ed25519");
    text(&mut public, key.public_key().as_ref());
    let head = |out: &mut Vec<u8>| {
        for part in [&b"media-ferry"[..], b"", b"sha256"] {
            text(out, part);
        }
    };
    let mut data = b"SSHSIG".to_vec();
    head(&mut data);
    text(&mut data, &Sha256::digest(message));
    let mut signed = Vec::new();
    text(&mut signed, b"ssh-ed25519");
    text(&mut signed, key.sign(&data).as_ref());
    let mut blob = b"SSHSIG\0\0\0\x01".to_vec();
    text(&mut blob, &public);
    head(&mut blob);
    text(&mut blob, &signed);
    let armored = format!(
        "-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n",
        base64(&blob)
    );
    (armored, format!("ssh-ed25519 {} test", base64(&public)))
}

/// Serves `sums` signed by `key`, which the app trusts, and `archive`, saying
/// it is `length` bytes.
fn serve(sums: String, archive: Vec<u8>, length: usize) -> Source {
    let (signed, key) = sign(&key(1), &sums);
    serve_signed(sums, signed, &key, archive, length)
}

fn key(seed: u8) -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap()
}

fn serve_signed(
    sums: String,
    signed: String,
    trusted: &str,
    archive: Vec<u8>,
    length: usize,
) -> Source {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let asked = lines.next().unwrap().unwrap();
            while lines.next().is_some_and(|l| !l.unwrap().is_empty()) {}
            assert!(asked.contains(&format!("/v{CURRENT}/")), "{asked}");
            let (body, length) = if asked.contains("SHA256SUMS.txt.sig") {
                (signed.as_bytes(), signed.len())
            } else if asked.contains("SHA256SUMS.txt") {
                (sums.as_bytes(), sums.len())
            } else {
                (&archive[..], length)
            };
            let head =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
        }
    });
    Source::on_this_computer(&base, trusted)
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
            zip.start_file(name, zip::write::FileOptions::default())
                .unwrap();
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

    let list =
        |version: &str, hash: &str| format!("# Media Ferry {version}\n{hash}  {}\n", NAMES.1);
    let hash = hex::encode(Sha256::digest(&archive));
    let sums = list(CURRENT, &hash);
    let wrong = list(CURRENT, &"0".repeat(64));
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
        (list(CURRENT, "nothing"), archive.clone(), "does not list"),
        // an older release, passed off as this one
        (list("0.0.1", &hash), archive.clone(), "another version"),
        // the connection drops half way
        (sums.clone(), cut, ""),
    ] {
        let source = serve(sums, archive, whole);
        let failed = install(&source, &release, &program, &go, &mut quiet).unwrap_err();
        assert!(failed.contains(why), "{failed}");
        assert_eq!(fs::read(&exe).unwrap(), before);
        assert_eq!(names(&program), [NAMES.0], "nothing is left behind");
    }

    let (signed, trusted) = sign(&key(1), &sums);
    let (by_another, _) = sign(&key(2), &sums);
    let changed = sums.replace("media-ferry", "Media-ferry");
    for (sums, signed, keys, why) in [
        (sums.clone(), by_another, &*trusted, "not signed"),
        (sums.clone(), String::new(), &*trusted, "not signed"),
        (changed, signed.clone(), &*trusted, "not signed"),
        (sums.clone(), signed, "", "without the keys"),
    ] {
        let source = serve_signed(sums, signed, keys, archive.clone(), whole);
        let failed = install(&source, &release, &program, &go, &mut quiet).unwrap_err();
        assert!(failed.contains(why), "{failed}");
        assert_eq!(names(&program), [NAMES.0]);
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
