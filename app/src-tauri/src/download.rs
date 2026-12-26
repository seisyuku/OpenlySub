//! Resumable, hash-verified downloads. No account or token is ever sent.
use openlysub_core::registry::ModelDef;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

/// Whether `path` holds a downloaded model: there, with the size models.json declares.
pub fn present(path: &Path, size: u64) -> bool {
    fs::metadata(path).is_ok_and(|x| x.len() == size)
}

pub fn fetch(m: &ModelDef, dir: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<(), String> {
    fetch_file(&m.url, &m.file, m.size, &m.sha256, dir, progress)
}

/// Downloads `url` to `dir/file`; a no-op when that file is already there with the expected size. A file of another
/// size (left from an earlier pin of the model, or cut short) is downloaded again and replaced.
pub fn fetch_file(url: &str, file: &str, size: u64, sha256: &str, dir: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let dst = dir.join(file);
    if present(&dst, size) && (file != "yamnet.tflite" || verified(&dst,size,sha256)?) {
        return Ok(());
    }
    let part = dir.join(format!("{file}.part"));
    let have = fs::metadata(&part).map(|x| x.len()).unwrap_or(0);
    if have >= size && have > 0 {
        return publish(&part, &dst, size, sha256);
    }
    let client = reqwest::blocking::Client::builder().user_agent("openlysub").timeout(None).build().map_err(|e| e.to_string())?;
    let mut req = client.get(url);
    if have > 0 {
        req = req.header("Range", format!("bytes={have}-"));
    }
    let mut resp = req.send().and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?;
    let resumed = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    let mut f = OpenOptions::new().create(true).write(true).append(resumed).truncate(!resumed).open(&part).map_err(|e| e.to_string())?;
    let mut done = if resumed { have } else { 0 };
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = resp.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        done += n as u64;
        progress(done, size);
    }
    drop(f);
    publish(&part, &dst, size, sha256)
}

fn publish(part: &Path, dst: &Path, size: u64, sha256: &str) -> Result<(), String> {
    if !verified(part, size, sha256)? {
        let _ = fs::remove_file(part);
        return Err(format!("{}: checksum mismatch, deleted partial file", dst.display()));
    }
    fs::rename(part, dst).map_err(|e| e.to_string())
}

/// A file length is useful for model discovery, but cannot establish installer integrity.
pub(crate) fn verified(path: &Path, size: u64, sha256: &str) -> Result<bool, String> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut r = fs::File::open(path).map_err(|e| e.to_string())?;
    loop {
        let n = r.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let got: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let length = r.metadata().map_err(|e| e.to_string())?.len();
    drop(r);
    Ok(got == sha256 && length == size)
}

#[test]
fn equal_size_does_not_verify_an_installer() {
    let file = std::env::temp_dir().join(format!("openlysub-check-{}", std::process::id()));
    let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    fs::File::create_new(&file).unwrap().write_all(b"abc").unwrap();
    assert!(verified(&file, 3, hash).unwrap());
    fs::write(&file, b"xyz").unwrap();
    assert!(present(&file, 3));
    assert!(!verified(&file, 3, hash).unwrap());
    fs::remove_file(&file).unwrap();
    assert!(verified(&file, 3, hash).is_err());
}

#[test]
fn interrupted_download_resumes_and_wrong_hash_never_publishes() {
    use std::net::TcpListener;
    let root = std::env::temp_dir().join(format!("openlysub-fetch-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let part = root.join("test.part");
    std::fs::write(&part, b"abc").unwrap();
    assert!(fetch_file("", "test", 3, "wrong", &root, &mut |_,_| {}).is_err());
    assert!(!part.exists() && !root.join("test").exists());
    std::fs::write(&part, b"a").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/test", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        let (mut socket, _) = listener.accept().unwrap();
        let headers: Vec<_> = BufReader::new(&socket).lines().map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
        assert!(headers.iter().any(|l| l.eq_ignore_ascii_case("range: bytes=1-")));
        socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 2\r\nContent-Range: bytes 1-2/3\r\n\r\nbc").unwrap();
    });
    fetch_file(&url, "test", 3, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", &root, &mut |_,_| {}).unwrap();
    server.join().unwrap();
    assert_eq!(std::fs::read(root.join("test")).unwrap(), b"abc");
    std::fs::remove_file(root.join("test")).unwrap();
    std::fs::remove_dir(root).unwrap();
}
