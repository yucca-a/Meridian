//! Pure-Rust zero-dependency HTTP/1.1 LAN File Server for Meridian Recovery.
//! Lets any browser (or `curl`) on the same Wi-Fi upload/download multi-GB ROMs
//! directly to `/sdcard` with constant 64 KiB streaming memory and HTTP Range support.

use anyhow::{bail, Context, Result};
use meridian_core::WebServerStatus;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub const DEFAULT_PORT: u16 = 8080;
const MAX_CONCURRENT_CONNS: usize = 8;
const STREAM_BUF_SIZE: usize = 64 * 1024;

struct ServerHandle {
    stop_flag: Arc<AtomicBool>,
    port: u16,
    root_dir: PathBuf,
    uploads: Arc<AtomicU64>,
    downloads: Arc<AtomicU64>,
}

static SERVER: OnceLock<Mutex<Option<ServerHandle>>> = OnceLock::new();

fn state() -> &'static Mutex<Option<ServerHandle>> {
    SERVER.get_or_init(|| Mutex::new(None))
}

/// Detect the device's active LAN IPv4 address (preferring Wi-Fi status, falling back
/// to routing table probe via unconnected UDP socket).
pub fn detect_lan_ipv4() -> Option<String> {
    let wifi_ip = crate::wifi::wifi_status().ip;
    if !wifi_ip.is_empty() && wifi_ip != "0.0.0.0" {
        return Some(wifi_ip);
    }
    // Non-blocking route lookup (sends zero packets on UDP connect)
    for target in ["192.168.1.1:80", "10.0.0.1:80", "8.8.8.8:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(target).is_ok() {
                if let Ok(SocketAddr::V4(v4)) = sock.local_addr() {
                    let ip = *v4.ip();
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        return Some(ip.to_string());
                    }
                }
            }
        }
    }
    None
}

fn default_root_dir() -> PathBuf {
    for p in ["/sdcard", "/data/media/0", "/data/local/tmp", "/tmp"] {
        let pb = PathBuf::from(p);
        if pb.is_dir() {
            return pb;
        }
    }
    PathBuf::from("/tmp")
}

pub fn status() -> WebServerStatus {
    let guard = state().lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(h) if !h.stop_flag.load(Ordering::Relaxed) => {
            let ip = detect_lan_ipv4().unwrap_or_else(|| "0.0.0.0".into());
            WebServerStatus {
                running: true,
                url: format!("http://{ip}:{}", h.port),
                root_dir: h.root_dir.to_string_lossy().to_string(),
                uploads: h.uploads.load(Ordering::Relaxed),
                downloads: h.downloads.load(Ordering::Relaxed),
            }
        }
        _ => WebServerStatus {
            running: false,
            url: String::new(),
            root_dir: default_root_dir().to_string_lossy().to_string(),
            uploads: 0,
            downloads: 0,
        },
    }
}

pub fn is_running() -> bool {
    status().running
}

pub fn start(root_dir: Option<PathBuf>, port: u16) -> Result<WebServerStatus> {
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(h) = guard.as_ref() {
        if !h.stop_flag.load(Ordering::Relaxed) {
            drop(guard);
            return Ok(status());
        }
    }

    let root = root_dir.unwrap_or_else(default_root_dir);
    if !root.is_dir() {
        bail!("共享目录不存在: {}", root.display());
    }
    let root = fs::canonicalize(&root).unwrap_or(root);

    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
        .with_context(|| format!("无法监听端口 {port}"))?;
    let actual_port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let uploads = Arc::new(AtomicU64::new(0));
    let downloads = Arc::new(AtomicU64::new(0));

    let stop_bg = Arc::clone(&stop_flag);
    let up_bg = Arc::clone(&uploads);
    let dn_bg = Arc::clone(&downloads);
    let root_bg = root.clone();

    std::thread::spawn(move || {
        let active_conns = Arc::new(AtomicUsize::new(0));
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _peer)) => {
                    if active_conns.load(Ordering::Relaxed) >= MAX_CONCURRENT_CONNS {
                        let mut s = stream;
                        let _ = send_simple(&mut s, 503, "Service Unavailable", "Too many connections");
                        continue;
                    }
                    let root_c = root_bg.clone();
                    let up_c = Arc::clone(&up_bg);
                    let dn_c = Arc::clone(&dn_bg);
                    let conns_c = Arc::clone(&active_conns);
                    conns_c.fetch_add(1, Ordering::Relaxed);
                    std::thread::spawn(move || {
                        let _ = handle_client(stream, &root_c, &up_c, &dn_c);
                        conns_c.fetch_sub(1, Ordering::Relaxed);
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(60));
                }
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(120));
                }
            }
        }
    });

    *guard = Some(ServerHandle {
        stop_flag,
        port: actual_port,
        root_dir: root,
        uploads,
        downloads,
    });
    drop(guard);
    Ok(status())
}

pub fn stop() -> Result<String> {
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(h) = guard.take() {
        h.stop_flag.store(true, Ordering::Relaxed);
    }
    Ok("无线文件服务已停止".into())
}

pub fn toggle() -> Result<WebServerStatus> {
    if is_running() {
        let _ = stop()?;
        Ok(status())
    } else {
        start(None, DEFAULT_PORT)
    }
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

fn handle_client(
    stream: TcpStream,
    root: &Path,
    uploads: &AtomicU64,
    downloads: &AtomicU64,
) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(60)))?;

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = req_line.trim_end().split_whitespace().collect();
    if parts.len() < 2 {
        let mut s = stream;
        let _ = send_simple(&mut s, 400, "Bad Request", "Malformed request");
        return Ok(());
    }
    let method = parts[0];
    let target = parts[1];
    let (route, qs) = target.split_once('?').unwrap_or((target, ""));
    let query = parse_query(qs);

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let mut writer = stream;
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
  await fetch('/mkdir?dir='+DIR+'&name='+encodeURIComponent(n),{{method:'POST'}});
  location.reload();
}}
async function delItem(p){{
  if(!confirm('确定删除？'))return;
  await fetch('/delete?path='+p,{{method:'POST'}});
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

    fn http_exchange(port: u16, req: &[u8]) -> Vec<u8> {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(req).unwrap();
        let mut resp = Vec::new();
        let _ = s.read_to_end(&mut resp);
        resp
    }

    #[test]
    fn http_server_upload_download_range_mkdir_delete_and_traversal_guard() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-web-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;

        let st = start(Some(dir.clone()), 0)?;
        assert!(st.running);
        let port: u16 = st.url.rsplit(':').next().unwrap().parse()?;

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
        assert!(!is_running());
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
