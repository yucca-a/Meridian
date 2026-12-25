//! Pure-Rust zero-dependency HTTP/1.1 LAN File Server for Meridian Recovery.
//! Authenticated browser transfers on trusted Wi-Fi, using a fresh password per session
//! directly to `/sdcard` with constant 64 KiB streaming memory and HTTP Range support.

use anyhow::{bail, Context, Result};
use meridian_core::WebServerStatus;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub const DEFAULT_PORT: u16 = 8080;
const MAX_CONCURRENT_CONNS: usize = 8;
const STREAM_BUF_SIZE: usize = 64 * 1024;

struct ServerHandle {
    session: Arc<Session>,
    listener_thread: std::thread::JoinHandle<()>,
}

struct Session {
    root_dir: File,
    root: PathBuf,
    address: SocketAddr,
    password: String,
    stopped: AtomicBool,
    uploads: AtomicU64,
    downloads: AtomicU64,
}

static SERVER_STATE: OnceLock<Mutex<Option<ServerHandle>>> = OnceLock::new();
static TOGGLE_LOCK: Mutex<()> = Mutex::new(());

fn server_state() -> &'static Mutex<Option<ServerHandle>> {
    SERVER_STATE.get_or_init(|| Mutex::new(None))
}

fn session_status(session: &Session) -> WebServerStatus {
    WebServerStatus {
        running: !session.stopped.load(Ordering::Acquire),
        url: format!("http://{}", session.address),
        root_dir: session.root.to_string_lossy().into_owned(),
        password: session.password.clone(),
        uploads: session.uploads.load(Ordering::Relaxed),
        downloads: session.downloads.load(Ordering::Relaxed),
    }
}

fn generate_password() -> Result<String> {
    let mut buf = [0u8; 6];
    let mut filled = 0usize;
    while filled < buf.len() {
        let ret = unsafe {
            libc::getrandom(
                buf[filled..].as_mut_ptr() as *mut libc::c_void,
                buf.len() - filled,
                0,
            )
        };
        if ret < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            bail!("无法生成安全随机密码: {}", err);
        }
        if ret == 0 {
            bail!("无法生成安全随机密码: getrandom 返回 0 字节");
        }
        filled += ret as usize;
    }

    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

fn reap_finished(workers: &mut Vec<(TcpStream, std::thread::JoinHandle<()>)>) {
    let mut i = 0;
    while i < workers.len() {
        if workers[i].1.is_finished() {
            let (ctrl_stream, handle) = workers.swap_remove(i);
            drop(ctrl_stream);
            let _ = handle.join();
        } else {
            i += 1;
        }
    }
}

fn run_listener(listener: TcpListener, session: Arc<Session>) {
    let mut workers: Vec<(TcpStream, std::thread::JoinHandle<()>)> =
        Vec::with_capacity(MAX_CONCURRENT_CONNS);

    while !session.stopped.load(Ordering::Acquire) {
        reap_finished(&mut workers);

        match listener.accept() {
            Ok((stream, _peer)) => {
                if workers.len() >= MAX_CONCURRENT_CONNS {
                    reap_finished(&mut workers);
                }
                if workers.len() >= MAX_CONCURRENT_CONNS {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    continue;
                }

                let _ = stream.set_nonblocking(false);
                let Ok(ctrl_stream) = stream.try_clone() else {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    continue;
                };

                let conn_session = Arc::clone(&session);
                match std::thread::Builder::new()
                    .name("meridian-http-conn".into())
                    .spawn(move || {
                        let _ = handle_client(stream, &conn_session);
                    }) {
                    Ok(handle) => workers.push((ctrl_stream, handle)),
                    Err(_) => {
                        let _ = ctrl_stream.shutdown(std::net::Shutdown::Both);
                    }
                }
            }
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    for (ctrl_stream, _) in &workers {
        let _ = ctrl_stream.shutdown(std::net::Shutdown::Both);
    }
    for (ctrl_stream, handle) in workers.drain(..) {
        drop(ctrl_stream);
        let _ = handle.join();
    }
}

pub fn status() -> WebServerStatus {
    let guard = server_state().lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(handle) => session_status(&handle.session),
        None => WebServerStatus::default(),
    }
}

fn start_at(root: PathBuf, root_dir: File, ip: Ipv4Addr, port: u16) -> Result<WebServerStatus> {
    // Refuse to start if the kernel cannot enforce the directory boundary.
    open_directory(&root_dir, "").context("系统不支持安全目录访问，无法启动共享")?;
    fs::read_dir(fd_path(&root_dir)).context("无法访问共享目录")?;
    let password = generate_password()?;
    let listener = TcpListener::bind(SocketAddr::from((ip, port)))
        .with_context(|| format!("无法绑定监听地址 {}:{}", ip, port))?;
    let address = listener.local_addr().context("无法获取监听地址")?;
    listener
        .set_nonblocking(true)
        .context("无法设置非阻塞监听模式")?;

    let mut guard = server_state().lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        bail!("文件共享服务已在运行");
    }

    let session = Arc::new(Session {
        root_dir,
        root,
        address,
        password,
        stopped: AtomicBool::new(false),
        uploads: AtomicU64::new(0),
        downloads: AtomicU64::new(0),
    });

    let listener_session = Arc::clone(&session);
    let listener_thread = std::thread::Builder::new()
        .name("meridian-http-listener".into())
        .spawn(move || run_listener(listener, listener_session))
        .context("无法启动文件共享监听线程")?;

    let status = session_status(&session);
    *guard = Some(ServerHandle {
        session,
        listener_thread,
    });
    Ok(status)
}

pub fn stop() -> Result<String> {
    let handle = {
        let mut guard = server_state().lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };

    let Some(handle) = handle else {
        return Ok("文件共享服务未运行".to_string());
    };

    handle.session.stopped.store(true, Ordering::Release);
    handle.listener_thread.join().map_err(|_| anyhow::anyhow!("无线文件服务异常退出"))?;
    Ok("文件共享服务已停止".to_string())
}

pub fn toggle() -> Result<WebServerStatus> {
    let _toggle_guard = TOGGLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if status().running {
        stop()?;
        return Ok(status());
    }
    if !crate::fbe::is_data_ce_unlocked() {
        bail!("请先解锁用户数据 (CE) 后再启动文件共享");
    }

    let wifi = crate::wifi::wifi_status();
    if !wifi.connected {
        bail!("Wi-Fi 未连接，无法启动文件共享");
    }

    let ip: Ipv4Addr = wifi
        .ip
        .trim()
        .parse()
        .context("Wi-Fi IP 地址无效，无法启动文件共享")?;
    if ip.is_loopback() || ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
        bail!("Wi-Fi IP 地址无效，无法启动文件共享");
    }

    let share_root = PathBuf::from("/data/media/0");
    if fs::canonicalize(&share_root)? != share_root {
        bail!("内置存储路径异常，已拒绝共享");
    }
    let data = File::open("/data")?;
    let media = open_directory(&data, "media/0").context("系统不支持安全目录访问或内置存储不可用")?;
    start_at(share_root, media, ip, DEFAULT_PORT)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    // Reject invalid UTF-8 instead of mapping it to a different, valid filename.
    String::from_utf8(out).unwrap_or_else(|_| "\0".into())
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(*b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn parse_query(qs: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in qs.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(percent_decode(k), percent_decode(v));
        } else {
            map.insert(percent_decode(pair), String::new());
        }
    }
    map
}

fn fd_path(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn open_beneath(root: &File, rel: &Path, flags: i32) -> io::Result<File> {
    let bytes = if rel.as_os_str().is_empty() {
        &b"."[..]
    } else {
        rel.as_os_str().as_bytes()
    };
    let c_path = CString::new(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains nul byte"))?;

    // SAFETY: `libc::open_how` is a C POD struct where all-zero is a valid initial state
    // before setting `flags`, `mode`, and `resolve`.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (flags | libc::O_CLOEXEC) as u64;
    how.mode = 0;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;

    // SAFETY: `root` is a valid open fd, `c_path` is NUL-terminated, and `how` is a valid
    // `open_how` struct whose exact byte size is passed to `SYS_openat2`.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            c_path.as_ptr(),
            &how as *const libc::open_how,
            std::mem::size_of::<libc::open_how>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: `fd` was just returned as a newly owned open file descriptor by `openat2`.
    Ok(unsafe { File::from_raw_fd(fd as libc::c_int) })
}

fn save_upload(
    dir: &File,
    name: &str,
    reader: &mut impl Read,
    len: u64,
    stopped: &AtomicBool,
) -> io::Result<()> {
    if !valid_name(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid upload name"));
    }
    struct TempGuard {
        path: PathBuf,
        armed: bool,
    }
    impl Drop for TempGuard {
        fn drop(&mut self) {
            if self.armed {
                let _ = fs::remove_file(&self.path);
            }
        }
    }

    static UPLOAD_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = UPLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("{UPLOAD_PREFIX}{}-{seq}", std::process::id());
    let tmp_path = fd_path(dir).join(&tmp_name);

    let c_tmp = CString::new(tmp_name.as_str())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid temp name"))?;
    let c_dest = CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid target name"))?;

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp_path)?;
    let mut guard = TempGuard {
        path: tmp_path,
        armed: true,
    };

    let mut buf = vec![0u8; STREAM_BUF_SIZE];
    let mut remaining = len;
    while remaining > 0 {
        if stopped.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "upload stopped"));
        }
        let to_read = (remaining as usize).min(buf.len());
        let n = match reader.read(&mut buf[..to_read]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF during upload",
                ));
            }
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        file.write_all(&buf[..n])?;
        remaining -= n as u64;
    }

    if stopped.load(Ordering::Acquire) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "upload stopped"));
    }

    file.sync_all()?;
    if stopped.load(Ordering::Acquire) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "upload stopped"));
    }
    drop(file);

    // SAFETY: `dir` is a valid open directory fd, `c_tmp` and `c_dest` are valid NUL-terminated
    // relative filenames, and `RENAME_NOREPLACE` ensures atomic non-overwriting publication.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            dir.as_raw_fd(),
            c_tmp.as_ptr(),
            dir.as_raw_fd(),
            c_dest.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }

    guard.armed = false;
    Ok(())
}

const UPLOAD_PREFIX: &str = ".meridian-upload-";

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name != "."
        && name != ".."
        && !name.starts_with(UPLOAD_PREFIX)
        && !name.chars().any(|c| c.is_control() || c == '/' || c == '\\')
}

fn shared_path(rel: &str) -> Result<&Path> {
    if !rel.is_empty() && !rel.split('/').all(valid_name) {
        bail!("共享路径无效");
    }
    Ok(Path::new(rel))
}

fn open_directory(root: &File, rel: &str) -> Result<File> {
    Ok(open_beneath(root, shared_path(rel)?, libc::O_RDONLY | libc::O_DIRECTORY)?)
}

// Resolve each descendant from a pinned directory. Never recurse across symlinks
// or nested mounts, and never delete a temporary file owned by an upload.
fn remove_entry(parent: &File, name: &str, depth: usize, stopped: &AtomicBool) -> Result<()> {
    if depth > 128 || !valid_name(name) || stopped.load(Ordering::Acquire) {
        bail!("拒绝删除");
    }
    let target = open_beneath(parent, Path::new(name), libc::O_PATH)?;
    let meta = target.metadata()?;
    let path = fd_path(parent).join(name);
    if meta.is_dir() {
        for item in fs::read_dir(fd_path(&target))? {
            let child = item?.file_name();
            remove_entry(&target, child.to_str().context("无效文件名")?, depth + 1, stopped)?;
        }
        fs::remove_dir(path)?;
    } else if meta.is_file() {
        fs::remove_file(path)?;
    } else {
        bail!("不支持此文件类型");
    }
    Ok(())
}

fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn send_simple(stream: &mut TcpStream, code: u16, reason: &str, body: &str) -> io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

fn authorized(header: &str, password: &str) -> bool {
    use base64::Engine;
    let Some((scheme, value)) = header.split_once(' ') else { return false };
    if !scheme.eq_ignore_ascii_case("Basic") || password.is_empty() {
        return false;
    }
    base64::engine::general_purpose::STANDARD.decode(value.trim())
        .is_ok_and(|v| v.strip_prefix(b"meridian:") == Some(password.as_bytes()))
}

fn handle_client(stream: TcpStream, session: &Session) -> Result<()> {
    let root = &session.root_dir;
    let uploads = &session.uploads;
    let downloads = &session.downloads;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(60)))?;

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    // Bound all headers together while leaving the upload body stream untouched.
    let mut head = Read::take(&mut reader, 16 * 1024);
    let mut req_line = String::new();
    head.read_line(&mut req_line)?;
    let mut parts = req_line.split_ascii_whitespace();
    let (Some(method), Some(target), Some("HTTP/1.1" | "HTTP/1.0"), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Ok(send_simple(&mut writer, 400, "Bad Request", "Malformed request")?);
    };
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        head.read_line(&mut line)?;
        if !line.ends_with('\n') {
            return Ok(send_simple(&mut writer, 400, "Bad Request", "Incomplete or oversized headers")?);
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        let Some((k, v)) = line.split_once(':') else {
            return Ok(send_simple(&mut writer, 400, "Bad Request", "Malformed header")?);
        };
        let key = k.to_ascii_lowercase();
        if k.trim() != k || (matches!(key.as_str(), "authorization" | "host" | "origin" | "content-length")
            && headers.contains_key(&key))
        {
            return Ok(send_simple(&mut writer, 400, "Bad Request", "Invalid header")?);
        }
        headers.insert(key, v.trim().to_string());
    }

    if session.stopped.load(Ordering::Acquire) {
        return Ok(());
    }
    let host = session.address.to_string();
    if headers.get("host") != Some(&host)
        || headers.get("origin").is_some_and(|origin| origin != &format!("http://{host}"))
        || (method != "GET" && headers.get("x-meridian").map(String::as_str) != Some("1"))
    {
        return Ok(send_simple(&mut writer, 403, "Forbidden", "Invalid request origin")?);
    }
    if !headers.get("authorization").is_some_and(|v| authorized(v, &session.password)) {
        writer.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"Meridian Recovery\"\r\nCache-Control: no-store\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        return Ok(());
    }
    if headers.contains_key("transfer-encoding") {
        return Ok(send_simple(&mut writer, 400, "Bad Request", "Unsupported transfer encoding")?);
    }
    let (route, qs) = target.split_once('?').unwrap_or((target, ""));
    let query = parse_query(qs);
    match (method, route) {
        ("GET", "/") => {
            let rel = query.get("dir").map_or("", String::as_str);
            let Ok(dir) = open_directory(root, rel) else {
                return Ok(send_simple(&mut writer, 403, "Forbidden", "Invalid directory")?);
            };
            let html = render_directory_html(&dir, rel)?;
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
                html.len()
            );
            writer.write_all(hdr.as_bytes())?;
            writer.write_all(html.as_bytes())?;
            writer.flush()?;
        }
        ("GET", "/download") => {
            let rel = query.get("path").map_or("", String::as_str);
            let file = shared_path(rel).and_then(|path| {
                Ok(open_beneath(root, path, libc::O_RDONLY | libc::O_NONBLOCK)?)
            });
            let Ok(file) = file else {
                return Ok(send_simple(&mut writer, 403, "Forbidden", "Invalid path")?);
            };
            if !file.metadata()?.is_file() {
                return Ok(send_simple(&mut writer, 404, "Not Found", "File not found")?);
            }
            serve_file(&mut writer, file, Path::new(rel), headers.get("range").map(String::as_str))?;
            downloads.fetch_add(1, Ordering::Relaxed);
        }
        ("POST" | "PUT", "/upload") => {
            let rel = query.get("dir").map_or("", String::as_str);
            let name = query.get("name").map_or("", String::as_str);
            if !valid_name(name) {
                return Ok(send_simple(&mut writer, 400, "Bad Request", "Invalid filename")?);
            }
            let Ok(dir) = open_directory(root, rel) else {
                return Ok(send_simple(&mut writer, 403, "Forbidden", "Invalid directory")?);
            };
            let Some(raw_len) = headers.get("content-length") else {
                return Ok(send_simple(&mut writer, 411, "Length Required", "Missing Content-Length")?);
            };
            let Ok(len) = raw_len.parse::<u64>() else {
                return Ok(send_simple(&mut writer, 400, "Bad Request", "Invalid length")?);
            };
            if !raw_len.bytes().all(|b| b.is_ascii_digit()) {
                return Ok(send_simple(&mut writer, 400, "Bad Request", "Invalid length")?);
            }
            if headers.get("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
                writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
                writer.flush()?;
            }
            match save_upload(&dir, name, &mut reader, len, &session.stopped) {
                Ok(()) => {
                    uploads.fetch_add(1, Ordering::Relaxed);
                    send_simple(&mut writer, 200, "OK", &format!("Uploaded {name} ({len} bytes)"))?;
                }
                Err(_) if session.stopped.load(Ordering::Acquire) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    send_simple(&mut writer, 409, "Conflict", "文件已存在，请更名后重试")?;
                }
                Err(_) => send_simple(&mut writer, 500, "Internal Server Error", "上传失败，文件未保存")?,
            }
        }
        ("POST", "/mkdir") => {
            let rel = query.get("dir").map_or("", String::as_str);
            let name = query.get("name").map_or("", String::as_str);
            let Ok(dir) = open_directory(root, rel) else {
                return Ok(send_simple(&mut writer, 403, "Forbidden", "Invalid directory")?);
            };
            if !valid_name(name) || fs::create_dir(fd_path(&dir).join(name)).is_err() {
                return Ok(send_simple(&mut writer, 409, "Conflict", "文件夹名称无效或已存在")?);
            }
            send_simple(&mut writer, 200, "OK", "Created")?;
        }
        ("POST" | "DELETE", "/delete") => {
            let rel = query.get("path").map_or("", String::as_str);
            let (parent, name) = rel.rsplit_once('/').unwrap_or(("", rel));
            if rel.starts_with('/') || !valid_name(name) {
                return Ok(send_simple(&mut writer, 403, "Forbidden", "Invalid path")?);
            }
            let Ok(dir) = open_directory(root, parent) else {
                return Ok(send_simple(&mut writer, 403, "Forbidden", "Invalid directory")?);
            };
            if remove_entry(&dir, name, 0, &session.stopped).is_err() {
                return Ok(send_simple(&mut writer, 403, "Forbidden", "删除未完成，请刷新目录")?);
            }
            send_simple(&mut writer, 200, "OK", "Deleted")?;
        }
        _ => {
            let _ = send_simple(&mut writer, 404, "Not Found", "Not Found");
        }
    }
    Ok(())
}

fn parse_range(header: &str, total: u64) -> Option<(u64, u64)> {
    let spec = header.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (s, e) = spec.split_once('-')?;
    if total == 0 {
        return None;
    }
    if s.is_empty() {
        let suffix: u64 = e.parse().ok()?;
        if suffix == 0 { return None; }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = s.parse().ok()?;
    let end: u64 = if e.is_empty() {
        total - 1
    } else {
        e.parse::<u64>().ok()?.min(total - 1)
    };
    if start <= end && start < total {
        Some((start, end))
    } else {
        None
    }
}

fn serve_file(writer: &mut TcpStream, mut f: File, path: &Path, range_hdr: Option<&str>) -> Result<()> {
    let total = f.metadata()?.len();
    let fname = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .replace('"', "_");
    let encoded = percent_encode(&fname);

    let (status_line, start, len, extra_hdr) = if let Some((s, e)) =
        range_hdr.and_then(|h| parse_range(h, total))
    {
        let len = e - s + 1;
        (
            "HTTP/1.1 206 Partial Content",
            s,
            len,
            format!("Content-Range: bytes {s}-{e}/{total}\r\n"),
        )
    } else {
        ("HTTP/1.1 200 OK", 0, total, String::new())
    };

    let hdr = format!(
        "{status_line}\r\nContent-Type: application/octet-stream\r\nContent-Length: {len}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nAccept-Ranges: bytes\r\n{extra_hdr}Content-Disposition: attachment; filename=\"{fname}\"; filename*=UTF-8''{encoded}\r\nConnection: close\r\n\r\n"
    );
    writer.write_all(hdr.as_bytes())?;
    f.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0u8; STREAM_BUF_SIZE];
    let mut rem = len;
    while rem > 0 {
        let want = (rem as usize).min(buf.len());
        let n = f.read(&mut buf[..want])?;
        if n == 0 {
            bail!("下载源文件提前结束");
        }
        writer.write_all(&buf[..n])?;
        rem -= n as u64;
    }
    writer.flush()?;
    Ok(())
}

fn render_directory_html(dir: &File, rel: &str) -> Result<String> {
    let display_path = format!("/sdcard/{rel}");
    let mut entries = Vec::new();
    for ent in fs::read_dir(fd_path(dir))? {
        let Ok(ent) = ent else { continue };
        let Ok(name) = ent.file_name().into_string() else { continue };
        if !valid_name(&name) {
            continue;
        }
        let Ok(item) = open_beneath(dir, Path::new(&name), libc::O_PATH) else { continue };
        let Ok(meta) = item.metadata() else { continue };
        if meta.is_dir() || meta.is_file() {
            entries.push((name, meta.is_dir(), meta.len()));
        }
    }
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));

    let mut rows = String::new();
    if !rel.is_empty() {
        let parent_rel = Path::new(&rel)
            .parent()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        rows.push_str(&format!(
            "<tr><td><a class='dir' href='/?dir={}'>⬆ 返回上一级</a></td><td>目录</td><td></td></tr>",
            percent_encode(&parent_rel)
        ));
    }
    for (name, is_dir, size) in entries {
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let enc = percent_encode(&child_rel);
        let esc_name = html_escape(&name);
        if is_dir {
            rows.push_str(&format!(
                "<tr><td><a class='dir' href='/?dir={enc}'>📁 {esc_name}</a></td><td>目录</td><td class='act'><button class='del' onclick=\"delItem('{enc}')\">删除</button></td></tr>"
            ));
        } else {
            rows.push_str(&format!(
                "<tr><td><a href='/download?path={enc}'>📄 {esc_name}</a></td><td>{}</td><td class='act'><a class='btn-sm' href='/download?path={enc}'>下载</a> <button class='del' onclick=\"delItem('{enc}')\">删除</button></td></tr>",
                human_size(size)
            ));
        }
    }

    let enc_dir = percent_encode(rel);
    Ok(format!(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Meridian Recovery · 无线文件传输</title>
<style>
:root{{--bg:#f4f6f9;--card:#fff;--fg:#111827;--muted:#6b7280;--acc:#2563eb;--bdr:#e5e7eb;--del:#dc2626}}
@media(prefers-color-scheme:dark){{:root{{--bg:#0f1116;--card:#181b22;--fg:#f3f4f6;--muted:#9ca3af;--acc:#3b82f6;--bdr:#2a2f3a;--del:#ef4444}}}}
body{{font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif;background:var(--bg);color:var(--fg);margin:0;padding:16px}}
.wrap{{max-width:920px;margin:0 auto}}
.card{{background:var(--card);border:1px solid var(--bdr);border-radius:16px;padding:18px;margin-bottom:16px}}
h1{{margin:0 0 6px;font-size:20px}} .path{{color:var(--muted);font-size:13px;word-break:break-all}}
.bar{{display:flex;gap:10px;flex-wrap:wrap;margin-top:12px}}
input[type=file],input[type=text]{{padding:8px 10px;border:1px solid var(--bdr);border-radius:10px;background:var(--bg);color:var(--fg)}}
button,.btn-sm{{background:var(--acc);color:#fff;border:none;border-radius:10px;padding:8px 14px;cursor:pointer;font-size:13px;text-decoration:none}}
button.del{{background:var(--del);padding:6px 10px}}
.prog{{height:8px;background:var(--bdr);border-radius:99px;overflow:hidden;margin-top:10px;display:none}}
.prog>div{{height:100%;width:0;background:var(--acc);transition:width .1s}}
#msg{{font-size:13px;color:var(--muted);margin-top:8px}}
table{{width:100%;border-collapse:collapse}} th,td{{text-align:left;padding:10px 8px;border-bottom:1px solid var(--bdr);font-size:14px}}
a{{color:var(--fg);text-decoration:none}} a.dir{{color:var(--acc);font-weight:600}} .act{{white-space:nowrap;text-align:right}}
</style></head><body><div class="wrap">
<div class="card"><h1>Meridian Recovery · 无线文件传输</h1><div class="path">当前目录：{}</div>
<div class="bar"><input id="fi" type="file" multiple><button onclick="uploadAll().catch(showError)">上传到手机</button>
<input id="dn" type="text" placeholder="新建文件夹名"><button onclick="mkDir()">新建</button></div>
<div class="prog" id="pb"><div id="pf"></div></div><div id="msg">同名文件不会覆盖 · 支持断点续传下载</div></div>
<div class="card"><table><thead><tr><th>名称</th><th>大小</th><th class="act">操作</th></tr></thead><tbody>{}</tbody></table></div>
</div><script>
const DIR="{}";
function showError(e){{document.getElementById('msg').textContent=String(e);}}
async function uploadAll(){{
  const files=document.getElementById('fi').files; if(!files.length)return;
  const pb=document.getElementById('pb'),pf=document.getElementById('pf'),msg=document.getElementById('msg');
  pb.style.display='block';
  for(let i=0;i<files.length;i++){{
    const f=files[i];
    await new Promise((res,rej)=>{{
      const x=new XMLHttpRequest();
      x.open('POST','/upload?dir='+DIR+'&name='+encodeURIComponent(f.name));
      x.setRequestHeader('X-Meridian','1');
      x.upload.onprogress=e=>{{if(e.lengthComputable){{const p=(e.loaded/e.total*100).toFixed(1);pf.style.width=p+'%';msg.textContent='正在上传 ('+(i+1)+'/'+files.length+') '+f.name+' · '+p+'%';}}}};
      x.onload=()=>x.status===200?res():rej(x.responseText);
      x.onerror=()=>rej('网络中断');
      x.send(f);
    }});
  }}
  location.reload();
}}
async function mkDir(){{
  const n=document.getElementById('dn').value.trim(); if(!n)return;
  const r=await fetch('/mkdir?dir='+DIR+'&name='+encodeURIComponent(n),{{method:'POST',headers:{{'X-Meridian':'1'}}}});
  if(!r.ok)return showError(await r.text());
  location.reload();
}}
async function delItem(p){{
  if(!confirm('确定删除？'))return;
  const r=await fetch('/delete?path='+p,{{method:'POST',headers:{{'X-Meridian':'1'}}}});
  if(!r.ok)return showError(await r.text());
  location.reload();
}}
</script></body></html>"#,
        html_escape(&display_path),
        rows,
        enc_dir
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_request(port: u16, req: &[u8]) -> Vec<u8> {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(req).unwrap();
        let mut resp = Vec::new();
        let _ = s.read_to_end(&mut resp);
        resp
    }

    fn client_headers(st: &WebServerStatus) -> String {
        use base64::Engine;
        let value = base64::engine::general_purpose::STANDARD
            .encode(format!("meridian:{}", st.password));
        format!("Host: {}\r\nAuthorization: Basic {value}\r\nX-Meridian: 1",
                st.url.trim_start_matches("http://"))
    }

    fn http_exchange(port: u16, req: &[u8]) -> Vec<u8> {
        let request = String::from_utf8_lossy(req).replacen("Host: localhost", &client_headers(&status()), 1);
        raw_request(port, request.as_bytes())
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("meridian_ut_{tag}_{}", std::process::id()));
        fs::create_dir(&p).unwrap();
        p
    }

    #[test]
    fn save_upload_competing_same_name() -> Result<()> {
        let path = temp_dir("race");
        let (d1, d2) = (File::open(&path)?, File::open(&path)?);
        let (a, b) = (b"payload-alpha".as_slice(), b"payload-beta!".as_slice());
        let (bar, stop) = (std::sync::Barrier::new(2), AtomicBool::new(false));
        let (r1, r2) = std::thread::scope(|s| {
            let t1 = s.spawn(|| {
                bar.wait();
                save_upload(&d1, "rom.zip", &mut io::Cursor::new(a), a.len() as u64, &stop)
            });
            let t2 = s.spawn(|| {
                bar.wait();
                save_upload(&d2, "rom.zip", &mut io::Cursor::new(b), b.len() as u64, &stop)
            });
            (t1.join().unwrap(), t2.join().unwrap())
        });
        let expected = match (r1, r2) {
            (Ok(()), Err(e)) if e.kind() == io::ErrorKind::AlreadyExists => a,
            (Err(e), Ok(())) if e.kind() == io::ErrorKind::AlreadyExists => b,
            other => panic!("expected one Ok and one AlreadyExists, got {other:?}"),
        };
        let entries: Vec<_> = fs::read_dir(&path)?.map(|e| e.unwrap().file_name()).collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("rom.zip")]);
        assert_eq!(fs::read(path.join("rom.zip"))?, expected);
        let _ = fs::remove_dir_all(&path);
        Ok(())
    }

    #[test]
    fn save_upload_truncated_and_cancelled_no_residue() -> Result<()> {
        let path = temp_dir("abort");
        let keep = path.join("keep.bin");
        fs::write(&keep, b"untouched")?;
        let dir = File::open(&path)?;

        let active = AtomicBool::new(false);
        let mut short = io::Cursor::new(b"short".as_slice());
        assert!(save_upload(&dir, "trunc.zip", &mut short, 32, &active).is_err());

        let cancelled = AtomicBool::new(true);
        let mut full = io::Cursor::new(b"complete".as_slice());
        assert!(save_upload(&dir, "cancel.zip", &mut full, 8, &cancelled).is_err());

        let entries: Vec<_> = fs::read_dir(&path)?.map(|e| e.unwrap().file_name()).collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("keep.bin")]);
        assert_eq!(fs::read(&keep)?, b"untouched");
        let _ = fs::remove_dir_all(&path);
        Ok(())
    }

    #[test]
    fn shared_directory_is_pinned_and_rejects_links() -> Result<()> {
        use std::os::unix::fs::symlink;
        assert_eq!(std::mem::size_of::<libc::open_how>(), 24);
        assert_eq!(std::mem::offset_of!(libc::open_how, resolve), 16);
        assert_eq!(libc::RENAME_NOREPLACE, 1);
        let base = std::env::temp_dir().join(format!("meridian-web-root-{}", std::process::id()));
        fs::create_dir(&base)?;
        let root = base.join("root");
        let other = base.join("outside");
        fs::create_dir(&root)?;
        fs::create_dir(&other)?;
        let opened = File::open(&root)?;
        let stopped = AtomicBool::new(false);
        symlink(&other, root.join("link"))?;
        assert!(open_directory(&opened, "link").is_err());
        assert!(remove_entry(&opened, "link", 0, &stopped).is_err());
        for name in ["..", "/tmp", "a//b", ".meridian-upload-test", "a\nb"] {
            assert!(shared_path(name).is_err());
        }
        assert!(shared_path(&percent_decode("%FF")).is_err());
        fs::create_dir_all(root.join("backup/sub"))?;
        fs::write(root.join("backup/sub/test"), b"payload")?;
        remove_entry(&opened, "backup", 0, &stopped)?;
        assert!(!root.join("backup").exists());
        fs::rename(&root, base.join("moved"))?;
        symlink(&other, &root)?;
        save_upload(&opened, "rom.zip", &mut &b"test"[..], 4, &stopped)?;
        assert_eq!(fs::read(base.join("moved/rom.zip"))?, b"test");
        assert_eq!(fs::read_dir(&other)?.count(), 0);
        fs::remove_dir_all(base)?;
        Ok(())
    }

    #[test]
    fn basic_credentials_are_session_scoped() -> Result<()> {
        use base64::Engine;
        let password = generate_password()?;
        assert_eq!(password.len(), 12);
        let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD
            .encode(format!("meridian:{password}")));
        assert!(authorized(&auth, &password));
        assert!(!authorized(&auth, "wrong"));
        assert!(!authorized("Basic ....", &password));
        assert!(!authorized("Bearer token", &password));
        Ok(())
    }

    #[test]
    fn http_server_upload_download_range_mkdir_delete_and_traversal_guard() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-web-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;

        let st = start_at(dir.clone(), File::open(&dir)?, Ipv4Addr::LOCALHOST, 0)?;
        assert!(st.running);
        let port: u16 = st.url.rsplit(':').next().unwrap().parse()?;
        let host = format!("127.0.0.1:{port}");
        assert_eq!(st.url, format!("http://{host}"));
        let anon = format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n");
        let response = raw_request(port, anon.as_bytes());
        assert!(response.starts_with(b"HTTP/1.1 401 "));
        assert!(String::from_utf8_lossy(&response).contains("WWW-Authenticate: Basic"));
        let headers = client_headers(&st);
        for hdr in [headers.replace("X-Meridian: 1", "X-Meridian: 0"),
                    format!("{headers}\r\nOrigin: http://example.invalid")] {
            let request = format!("POST /mkdir?name=blocked HTTP/1.1\r\n{hdr}\r\n\r\n");
            assert!(raw_request(port, request.as_bytes()).starts_with(b"HTTP/1.1 403 "));
        }
        assert!(!dir.join("blocked").exists());

        // 1. Upload streaming payload
        let body = b"Meridian-WiFi-Transfer-Payload-123456";
        let up_req = format!(
            "POST /upload?dir=&name=rom.bin HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let mut raw = up_req.into_bytes();
        raw.extend_from_slice(body);
        let up_resp = String::from_utf8_lossy(&http_exchange(port, &raw)).to_string();
        assert!(up_resp.starts_with("HTTP/1.1 200 OK"), "resp={up_resp}");
        assert_eq!(fs::read(dir.join("rom.bin"))?, body);
        for (header, expected) in [
            ("", "411"),
            ("Content-Length: bad\r\n", "400"),
            ("Content-Length: 0\r\nContent-Length: 1\r\n", "400"),
            ("Transfer-Encoding: chunked\r\n", "400"),
            ("Content-Length: 0\r\n", "409"),
        ] {
            let req = format!("POST /upload?name=rom.bin HTTP/1.1\r\n{headers}\r\n{header}\r\n");
            let response = raw_request(port, req.as_bytes());
            assert!(response.starts_with(format!("HTTP/1.1 {expected} ").as_bytes()));
            assert_eq!(fs::read(dir.join("rom.bin"))?, body);
        }
        assert_eq!(status().uploads, 1);

        // 2. Directory listing contains rom.bin
        let list_resp = String::from_utf8_lossy(&http_exchange(
            port,
            b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n",
        ))
        .to_string();
        assert!(list_resp.contains("rom.bin"));

        // 3. Full download + Range download
        let dl_resp = http_exchange(
            port,
            b"GET /download?path=rom.bin HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(dl_resp.ends_with(body));

        let range_resp = http_exchange(
            port,
            b"GET /download?path=rom.bin HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-7\r\n\r\n",
        );
        let range_str = String::from_utf8_lossy(&range_resp);
        assert!(range_str.starts_with("HTTP/1.1 206 Partial Content"));
        assert!(range_resp.ends_with(b"Meridian"));

        // 4. Mkdir + Delete
        let mk_resp = String::from_utf8_lossy(&http_exchange(
            port,
            b"POST /mkdir?dir=&name=FlashZips HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
        ))
        .to_string();
        assert!(mk_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(dir.join("FlashZips").is_dir());

        let del_resp = String::from_utf8_lossy(&http_exchange(
            port,
            b"POST /delete?path=rom.bin HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
        ))
        .to_string();
        assert!(del_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(!dir.join("rom.bin").exists());

        // 5. Path traversal must be rejected
        let trav = String::from_utf8_lossy(&http_exchange(
            port,
            b"GET /download?path=../../etc/passwd HTTP/1.1\r\nHost: localhost\r\n\r\n",
        ))
        .to_string();
        assert!(trav.starts_with("HTTP/1.1 403 Forbidden"));

        let _ = stop()?;
        assert!(!status().running);
        let next = start_at(dir.clone(), File::open(&dir)?, Ipv4Addr::LOCALHOST, port)?;
        assert_ne!(next.password, st.password);
        let old = format!("GET / HTTP/1.1\r\n{headers}\r\n\r\n");
        assert!(raw_request(port, old.as_bytes()).starts_with(b"HTTP/1.1 401 "));
        let mut pending = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
        pending.set_read_timeout(Some(Duration::from_secs(2)))?;
        let partial = format!(
            "POST /upload?name=pending.bin HTTP/1.1\r\n{}\r\nContent-Length: 1000\r\nExpect: 100-continue\r\n\r\n",
            client_headers(&next)
        );
        pending.write_all(partial.as_bytes())?;
        let mut reply = [0; 25];
        pending.read_exact(&mut reply)?;
        assert_eq!(&reply, b"HTTP/1.1 100 Continue\r\n\r\n");
        pending.write_all(b"partial")?;
        stop()?;
        assert!(!dir.join("pending.bin").exists());
        assert!(fs::read_dir(&dir)?.all(|e| e.unwrap().file_name() == "FlashZips"));
        let mut b = [0; 1];
        match pending.read(&mut b) {
            Ok(n) => assert_eq!(n, 0),
            Err(e) => assert_eq!(e.kind(), io::ErrorKind::ConnectionReset),
        }
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
