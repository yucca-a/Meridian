//! Pure-Rust zero-dependency HTTP/1.1 LAN File Server for Meridian Recovery.
//! Authenticated browser transfers on trusted Wi-Fi, using a fresh password per session
//! directly to `/sdcard` with constant 64 KiB streaming memory and HTTP Range support.

use anyhow::{bail, Context, Result};
use meridian_core::WebServerStatus;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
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

fn start_at(root: PathBuf, ip: Ipv4Addr, port: u16) -> Result<WebServerStatus> {
    let canonical_root = fs::canonicalize(&root)
        .with_context(|| format!("无法访问共享目录: {}", root.display()))?;
    if !canonical_root.is_dir() {
        bail!("共享路径不是目录: {}", canonical_root.display());
    }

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
        root: canonical_root,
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
    start_at(share_root, ip, DEFAULT_PORT)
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
    String::from_utf8_lossy(&out).to_string()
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

/// Safely resolve a client-supplied relative path strictly inside `root`.
fn safe_resolve(root: &Path, rel: &str) -> Result<PathBuf> {
    if rel.contains('\0') {
        bail!("invalid path");
    }
    let trimmed = rel.trim_start_matches('/');
    if trimmed.is_empty() {
        return Ok(root.to_path_buf());
    }
    let rel_path = Path::new(trimmed);
    let mut out = root.to_path_buf();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => out.push(seg),
            Component::CurDir => {}
            _ => bail!("path traversal rejected"),
        }
    }
    if out.exists() {
        let canon = fs::canonicalize(&out)?;
        if !canon.starts_with(root) {
            bail!("symlink escape rejected");
        }
        Ok(canon)
    } else {
        if let Some(parent) = out.parent() {
            if parent.exists() {
                let canon_p = fs::canonicalize(parent)?;
                if !canon_p.starts_with(root) {
                    bail!("parent escape rejected");
                }
            }
        }
        Ok(out)
    }
}

fn valid_single_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        bail!("invalid filename");
    }
    Ok(trimmed.to_string())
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
    let root = session.root.as_path();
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
    let (route, qs) = target.split_once('?').unwrap_or((target, ""));
    let query = parse_query(qs);
    match (method, route) {
        ("GET", "/") => {
            let rel = query.get("dir").map(String::as_str).unwrap_or("");
            let Ok(dir) = safe_resolve(root, rel) else {
                let _ = send_simple(&mut writer, 403, "Forbidden", "Invalid directory");
                return Ok(());
            };
            if !dir.is_dir() {
                let _ = send_simple(&mut writer, 404, "Not Found", "Directory not found");
                return Ok(());
            }
            let html = render_directory_html(root, &dir)?;
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                html.len()
            );
            writer.write_all(hdr.as_bytes())?;
            writer.write_all(html.as_bytes())?;
            writer.flush()?;
        }
        ("GET", "/download") => {
            let rel = query.get("path").map(String::as_str).unwrap_or("");
            let Ok(path) = safe_resolve(root, rel) else {
                let _ = send_simple(&mut writer, 403, "Forbidden", "Invalid path");
                return Ok(());
            };
            if !path.is_file() {
                let _ = send_simple(&mut writer, 404, "Not Found", "File not found");
                return Ok(());
            }
            serve_file(&mut writer, &path, headers.get("range").map(String::as_str))?;
            downloads.fetch_add(1, Ordering::Relaxed);
        }
        ("POST" | "PUT", "/upload") => {
            let rel_dir = query.get("dir").map(String::as_str).unwrap_or("");
            let raw_name = query.get("name").map(String::as_str).unwrap_or("");
            let Ok(dir) = safe_resolve(root, rel_dir) else {
                let _ = send_simple(&mut writer, 403, "Forbidden", "Invalid directory");
                return Ok(());
            };
            let Ok(fname) = valid_single_name(raw_name) else {
                let _ = send_simple(&mut writer, 400, "Bad Request", "Invalid filename");
                return Ok(());
            };
            if !dir.is_dir() {
                let _ = send_simple(&mut writer, 404, "Not Found", "Target dir not found");
                return Ok(());
            }
            let content_len: u64 = headers
                .get("content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            if headers
                .get("expect")
                .is_some_and(|e| e.eq_ignore_ascii_case("100-continue"))
            {
                let _ = writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                let _ = writer.flush();
            }

            let tmp_name = format!(
                ".meridian-upload-{}-{}.tmp",
                std::process::id(),
                uploads.load(Ordering::Relaxed)
            );
            let tmp_path = dir.join(tmp_name);
            let dst_path = dir.join(&fname);
            let write_res: Result<u64> = (|| {
                let mut f = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&tmp_path)?;
                let mut buf = vec![0u8; STREAM_BUF_SIZE];
                let mut remaining = content_len;
                let mut written = 0u64;
                while remaining > 0 {
                    let want = (remaining as usize).min(buf.len());
                    let n = reader.read(&mut buf[..want])?;
                    if n == 0 {
                        bail!("客户端上传中断（已收到 {written}/{content_len} 字节）");
                    }
                    f.write_all(&buf[..n])?;
                    remaining -= n as u64;
                    written += n as u64;
                }
                f.sync_all()?;
                Ok(written)
            })();
            match write_res {
                Ok(written) => {
                    if session.stopped.load(Ordering::Acquire) {
                        let _ = fs::remove_file(&tmp_path);
                        return Ok(());
                    }
                    fs::rename(&tmp_path, &dst_path)?;
                    uploads.fetch_add(1, Ordering::Relaxed);
                    let _ = send_simple(
                        &mut writer,
                        200,
                        "OK",
                        &format!("Uploaded {fname} ({written} bytes)"),
                    );
                }
                Err(e) => {
                    let _ = fs::remove_file(&tmp_path);
                    let _ = send_simple(&mut writer, 500, "Internal Server Error", &e.to_string());
                }
            }
        }
        ("POST", "/mkdir") => {
            let rel_dir = query.get("dir").map(String::as_str).unwrap_or("");
            let raw_name = query.get("name").map(String::as_str).unwrap_or("");
            let (Ok(dir), Ok(name)) = (safe_resolve(root, rel_dir), valid_single_name(raw_name)) else {
                let _ = send_simple(&mut writer, 400, "Bad Request", "Invalid folder name");
                return Ok(());
            };
            fs::create_dir_all(dir.join(name))?;
            let _ = send_simple(&mut writer, 200, "OK", "Created");
        }
        ("POST" | "DELETE", "/delete") => {
            let rel = query.get("path").map(String::as_str).unwrap_or("");
            let Ok(path) = safe_resolve(root, rel) else {
                let _ = send_simple(&mut writer, 403, "Forbidden", "Invalid path");
                return Ok(());
            };
            if path == root {
                let _ = send_simple(&mut writer, 403, "Forbidden", "Cannot delete root");
                return Ok(());
            }
            if path.is_dir() {
                fs::remove_dir_all(&path)?;
            } else if path.exists() {
                fs::remove_file(&path)?;
            }
            let _ = send_simple(&mut writer, 200, "OK", "Deleted");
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

fn serve_file(writer: &mut TcpStream, path: &Path, range_hdr: Option<&str>) -> Result<()> {
    let mut f = File::open(path)?;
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
        "{status_line}\r\nContent-Type: application/octet-stream\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\n{extra_hdr}Content-Disposition: attachment; filename=\"{fname}\"; filename*=UTF-8''{encoded}\r\nConnection: close\r\n\r\n"
    );
    writer.write_all(hdr.as_bytes())?;
    f.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0u8; STREAM_BUF_SIZE];
    let mut rem = len;
    while rem > 0 {
        let want = (rem as usize).min(buf.len());
        let n = f.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        rem -= n as u64;
    }
    writer.flush()?;
    Ok(())
}

fn render_directory_html(root: &Path, dir: &Path) -> Result<String> {
    let rel = dir
        .strip_prefix(root)
        .unwrap_or(Path::new(""))
        .to_string_lossy()
        .replace('\\', "/");
    let display_path = if rel.is_empty() {
        root.to_string_lossy().to_string()
    } else {
        format!("{}/{}", root.display(), rel)
    };

    let mut entries = Vec::new();
    for ent in fs::read_dir(dir)? {
        let Ok(ent) = ent else { continue };
        let name = ent.file_name().to_string_lossy().to_string();
        if name.starts_with(".meridian-upload-") {
            continue;
        }
        let Ok(meta) = ent.metadata() else { continue };
        entries.push((name, meta.is_dir(), meta.len()));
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

    let enc_dir = percent_encode(&rel);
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
<div class="bar"><input id="fi" type="file" multiple><button onclick="uploadAll()">上传到手机</button>
<input id="dn" type="text" placeholder="新建文件夹名"><button onclick="mkDir()">新建</button></div>
<div class="prog" id="pb"><div id="pf"></div></div><div id="msg">支持大体积 ROM 流式直传与断点续传下载</div></div>
<div class="card"><table><thead><tr><th>名称</th><th>大小</th><th class="act">操作</th></tr></thead><tbody>{}</tbody></table></div>
</div><script>
const DIR="{}";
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
  await fetch('/mkdir?dir='+DIR+'&name='+encodeURIComponent(n),{{method:'POST',headers:{{'X-Meridian':'1'}}}});
  location.reload();
}}
async function delItem(p){{
  if(!confirm('确定删除？'))return;
  await fetch('/delete?path='+p,{{method:'POST',headers:{{'X-Meridian':'1'}}}});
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

        let st = start_at(dir.clone(), Ipv4Addr::LOCALHOST, 0)?;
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
        let next = start_at(dir.clone(), Ipv4Addr::LOCALHOST, port)?;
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
