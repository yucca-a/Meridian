// AOSP bootable/recovery: install/adb_install.cpp, minadbd/{include/minadbd/types.h,minadbd_services.cpp}.
use anyhow::{ensure, Context, Result};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(50);

fn status(ok: bool) -> [u8; 8] {
    let mut buf = *b"STAT\0\0\0\0";
    buf[4..].copy_from_slice(&u32::from(!ok).to_ne_bytes());
    buf
}

fn wait_install(socket: &mut UnixStream, cancel: &AtomicBool) -> Result<bool> {
    socket.set_read_timeout(Some(POLL))?;
    let mut frame = [0; 8];
    let mut offset = 0;
    while offset < frame.len() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        match socket.read(&mut frame[offset..]) {
            Ok(0) => anyhow::bail!("minadbd 在安装前断开"),
            Ok(n) => offset += n,
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(e) => return Err(e.into()),
        }
    }
    ensure!(&frame == b"COMD\0\0\0\0", "minadbd 安装指令无效");
    Ok(true)
}

fn install<T>(child: &mut Child, cancel: &AtomicBool, pkg: &Path, flash: &mut dyn FnMut(&Path) -> Result<T>) -> Result<Option<T>> {
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if let Some(code) = child.try_wait()? {
            anyhow::bail!("minadbd 在刷入前退出 ({code})");
        }
        if pkg.try_exists()? {
            return flash(pkg).map(Some);
        }
        ensure!(start.elapsed() < Duration::from_secs(15), "等待 FUSE 挂载超时");
        std::thread::sleep(POLL);
    }
}

fn prop(key: &str, value: &str) -> Result<()> {
    ensure!(Command::new("setprop").args([key, value]).status()?.success(), "设置 {key}={value} 失败");
    Ok(())
}

pub fn run<T>(cancel: &AtomicBool, flash: &mut dyn FnMut(&Path) -> Result<T>) -> Result<Option<T>> {
    let pkg = Path::new("/sideload/package.zip");
    ensure!(!pkg.try_exists()?, "已有 Sideload 挂载，请先退出旧会话");
    let (mut socket, daemon) = UnixStream::pair()?;
    let result = (|| {
        prop("ctl.stop", "adbd")?;
        prop("sys.usb.config", "none")?;
        std::thread::sleep(Duration::from_millis(350));
        // Hand the dedicated endpoint to exec as fd 0. No inheritable fd in other workers.
        let mut child = Command::new("/system/bin/minadbd")
            .args(["--socket_fd", "0"])
            .stdin(Stdio::from(OwnedFd::from(daemon)))
            .spawn()?;
        let session: Result<Option<T>> = (|| {
            prop("sys.usb.config", "sideload")?;
            if !wait_install(&mut socket, cancel)? {
                return Ok(None);
            }
            let result = install(&mut child, cancel, pkg, flash);
            // FUSE exits on stat, then minadbd reads STAT and finishes the host transfer.
            let _ = std::fs::metadata("/sideload/exit");
            let reply = socket.write_all(&status(matches!(result, Ok(Some(_)))));
            let start = Instant::now();
            while child.try_wait()?.is_none() && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(POLL);
            }
            let value = result?;
            reply.context("发送 Sideload 结果失败")?;
            Ok(value)
        })();
        let _ = child.kill();
        let _ = child.wait();
        session
    })();
    let _ = prop("sys.usb.config", "none");
    let config = prop("sys.usb.config", "adb");
    let restart = prop("ctl.start", "adbd");
    let value = result?;
    config?;
    restart?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_status_and_cancel() {
        let (mut rx, mut tx) = UnixStream::pair().unwrap();
        tx.write_all(b"COMD\0\0\0\0COMD\x01\0\0\0").unwrap();
        let cancel = AtomicBool::new(false);
        assert!(wait_install(&mut rx, &cancel).unwrap());
        assert!(wait_install(&mut rx, &cancel).is_err());
        cancel.store(true, Ordering::Relaxed);
        assert!(!wait_install(&mut rx, &cancel).unwrap());
        assert_eq!(&status(true), b"STAT\0\0\0\0");
        assert_eq!(&status(false), b"STAT\x01\0\0\0");
    }

    #[test]
    fn flash_only_while_provider_alive() {
        let mut child = Command::new("sleep").arg("10").spawn().unwrap();
        let cancel = AtomicBool::new(false);
        let pkg = Path::new("/dev/null");
        assert_eq!(install(&mut child, &cancel, pkg, &mut |_| Ok(42)).unwrap(), Some(42));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(install::<()>(&mut child, &cancel, pkg, &mut |_| panic!()).is_err());
    }
}
