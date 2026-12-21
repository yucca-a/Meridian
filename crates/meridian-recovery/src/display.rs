//! Clean-room Linux DRM/KMS Atomic + PageFlip + fbdev fallback display backend for Meridian.
//! Uses Linux kernel UAPI ioctls directly so the recovery binary stays 100% static (musl)
//! with zero external C library dependencies.

use anyhow::{bail, Context, Result};
use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};
use tiny_skia::Pixmap;

// ---------------------------------------------------------------------------
// Linux DRM/KMS UAPI structs & ioctl constants (verified on x86_64 & aarch64)
// ---------------------------------------------------------------------------

const DRM_IOCTL_SET_CLIENT_CAP: libc::c_ulong = 0x4010640d;
const DRM_IOCTL_PRIME_HANDLE_TO_FD: libc::c_ulong = 0xc00c642d;
const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x40086200;
const DMA_BUF_SYNC_WRITE: u64 = 0x2;
const DMA_BUF_SYNC_START: u64 = 0x0;
const DMA_BUF_SYNC_END: u64 = 0x4;
const DRM_IOCTL_SET_MASTER: libc::c_ulong = 0x641e;
const DRM_IOCTL_DROP_MASTER: libc::c_ulong = 0x641f;
const DRM_IOCTL_MODE_GETRESOURCES: libc::c_ulong = 0xc04064a0;
const DRM_IOCTL_MODE_GETCRTC: libc::c_ulong = 0xc06864a1;
const DRM_IOCTL_MODE_SETCRTC: libc::c_ulong = 0xc06864a2;
const DRM_IOCTL_MODE_GETENCODER: libc::c_ulong = 0xc01464a6;
const DRM_IOCTL_MODE_GETCONNECTOR: libc::c_ulong = 0xc05064a7;
const DRM_IOCTL_MODE_GETPROPERTY: libc::c_ulong = 0xc04064aa;
const DRM_IOCTL_MODE_ADDFB: libc::c_ulong = 0xc01c64ae;
const DRM_IOCTL_MODE_RMFB: libc::c_ulong = 0xc00464af;
const DRM_IOCTL_MODE_PAGE_FLIP: libc::c_ulong = 0xc01864b0;
const DRM_IOCTL_MODE_DIRTYFB: libc::c_ulong = 0xc01864b1;
const DRM_IOCTL_MODE_CREATE_DUMB: libc::c_ulong = 0xc02064b2;
const DRM_IOCTL_MODE_MAP_DUMB: libc::c_ulong = 0xc01064b3;
const DRM_IOCTL_MODE_DESTROY_DUMB: libc::c_ulong = 0xc00464b4;
const DRM_IOCTL_MODE_GETPLANERESOURCES: libc::c_ulong = 0xc01064b5;
const DRM_IOCTL_MODE_GETPLANE: libc::c_ulong = 0xc02064b6;
const DRM_IOCTL_MODE_ADDFB2: libc::c_ulong = 0xc06864b8;
const DRM_IOCTL_MODE_OBJ_GETPROPERTIES: libc::c_ulong = 0xc02064b9;
const DRM_IOCTL_MODE_ATOMIC: libc::c_ulong = 0xc03864bc;

const DRM_CLIENT_CAP_UNIVERSAL_PLANES: u64 = 2;
const DRM_CLIENT_CAP_ATOMIC: u64 = 3;
const DRM_MODE_OBJECT_PLANE: u32 = 0xeeeeeeee;
const DRM_PLANE_TYPE_PRIMARY: u64 = 1;
const DRM_MODE_PAGE_FLIP_EVENT: u32 = 0x1;

const DRM_MODE_CONNECTED: u32 = 1;
const DRM_MODE_CONNECTOR_DSI: u32 = 16;
const DRM_MODE_TYPE_PREFERRED: u32 = 1 << 3;

/// FourCC 'XR24' (DRM_FORMAT_XRGB8888: B, G, R, X in little-endian memory).
const DRM_FORMAT_XRGB8888: u32 =
    (b'X' as u32) | ((b'R' as u32) << 8) | ((b'2' as u32) << 16) | ((b'4' as u32) << 24);

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmSetClientCap {
    capability: u64,
    value: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeCardRes {
    fb_id_ptr: u64,
    crtc_id_ptr: u64,
    connector_id_ptr: u64,
    encoder_id_ptr: u64,
    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DrmModeModeInfo {
    clock: u32,
    hdisplay: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    vdisplay: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    vrefresh: u32,
    flags: u32,
    type_: u32,
    name: [u8; 32],
}

impl Default for DrmModeModeInfo {
    fn default() -> Self {
        Self {
            clock: 0,
            hdisplay: 0,
            hsync_start: 0,
            hsync_end: 0,
            htotal: 0,
            hskew: 0,
            vdisplay: 0,
            vsync_start: 0,
            vsync_end: 0,
            vtotal: 0,
            vscan: 0,
            vrefresh: 0,
            flags: 0,
            type_: 0,
            name: [0; 32],
        }
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeGetConnector {
    encoders_ptr: u64,
    modes_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeGetEncoder {
    encoder_id: u32,
    encoder_type: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeCrtc {
    set_connectors_ptr: u64,
    count_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: DrmModeModeInfo,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeCreateDumb {
    height: u32,
    width: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeMapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeDestroyDumb {
    handle: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeFbCmd {
    fb_id: u32,
    width: u32,
    height: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeFbCmd2 {
    fb_id: u32,
    width: u32,
    height: u32,
    pixel_format: u32,
    flags: u32,
    handles: [u32; 4],
    pitches: [u32; 4],
    offsets: [u32; 4],
    modifier: [u64; 4],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeFbDirtyCmd {
    fb_id: u32,
    flags: u32,
    color: u32,
    num_clips: u32,
    clips_ptr: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeCrtcPageFlip {
    crtc_id: u32,
    fb_id: u32,
    flags: u32,
    reserved: u32,
    user_data: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeGetPlaneRes {
    plane_id_ptr: u64,
    count_planes: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeGetPlane {
    plane_id: u32,
    crtc_id: u32,
    fb_id: u32,
    possible_crtcs: u32,
    gamma_size: u32,
    count_format_types: u32,
    format_type_ptr: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeObjGetProperties {
    props_ptr: u64,
    prop_values_ptr: u64,
    count_props: u32,
    obj_id: u32,
    obj_type: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DrmModeGetProperty {
    values_ptr: u64,
    enum_blob_ptr: u64,
    prop_id: u32,
    flags: u32,
    name: [u8; 32],
    count_values: u32,
    count_enum_blobs: u32,
}

impl Default for DrmModeGetProperty {
    fn default() -> Self {
        Self {
            values_ptr: 0,
            enum_blob_ptr: 0,
            prop_id: 0,
            flags: 0,
            name: [0; 32],
            count_values: 0,
            count_enum_blobs: 0,
        }
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeAtomic {
    flags: u32,
    count_objs: u32,
    objs_ptr: u64,
    count_props_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    reserved: u64,
    user_data: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmPrimeHandle {
    handle: u32,
    flags: u32,
    fd: i32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DmaBufSync {
    flags: u64,
}

struct DumbBuffer {
    handle: u32,
    fb_id: u32,
    dma_fd: i32,
    pitch: usize,
    size: usize,
    ptr: *mut u8,
}

pub struct DrmDisplay {
    file: File,
    connector_id: u32,
    crtc_id: u32,
    primary_plane_id: u32,
    plane_fb_id_prop: u32,
    mode: DrmModeModeInfo,
    bufs: [DumbBuffer; 3],
    back: usize,
    mode_set: bool,
    row_buf: Vec<u32>,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub last_flip_mode: &'static str,
}

impl DrmDisplay {
    pub fn open() -> Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(3);
        let file = loop {
            let opened = OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/dri/card0")
                .or_else(|_| OpenOptions::new().read(true).write(true).open("/dev/dri/card1"));
            match opened {
                Ok(f) => break f,
                Err(e) => {
                    if Instant::now() >= deadline {
                        return Err(e).context("Unable to open /dev/dri/card0 or card1");
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        };

        let fd = file.as_raw_fd();
        unsafe {
            let _ = libc::ioctl(fd, DRM_IOCTL_SET_MASTER as _);
            let mut cap_planes = DrmSetClientCap {
                capability: DRM_CLIENT_CAP_UNIVERSAL_PLANES,
                value: 1,
            };
            let _ = libc::ioctl(fd, DRM_IOCTL_SET_CLIENT_CAP as _, &mut cap_planes);
            let mut cap_atomic = DrmSetClientCap {
                capability: DRM_CLIENT_CAP_ATOMIC,
                value: 1,
            };
            let _ = libc::ioctl(fd, DRM_IOCTL_SET_CLIENT_CAP as _, &mut cap_atomic);
        }

        // 1. Enumerate DRM resources
        let mut res = DrmModeCardRes::default();
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES as _, &mut res) } < 0 {
            bail!("DRM_IOCTL_MODE_GETRESOURCES (pass 1) failed");
        }
        let mut fbs = vec![0u32; res.count_fbs.max(1) as usize];
        let mut crtcs = vec![0u32; res.count_crtcs.max(1) as usize];
        let mut connectors = vec![0u32; res.count_connectors.max(1) as usize];
        let mut encoders = vec![0u32; res.count_encoders.max(1) as usize];
        res.fb_id_ptr = fbs.as_mut_ptr() as u64;
        res.crtc_id_ptr = crtcs.as_mut_ptr() as u64;
        res.connector_id_ptr = connectors.as_mut_ptr() as u64;
        res.encoder_id_ptr = encoders.as_mut_ptr() as u64;
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES as _, &mut res) } < 0 {
            bail!("DRM_IOCTL_MODE_GETRESOURCES (pass 2) failed");
        }
        crtcs.truncate(res.count_crtcs as usize);
        connectors.truncate(res.count_connectors as usize);

        if connectors.is_empty() || crtcs.is_empty() {
            bail!(
                "DRM card has no connectors ({}) or crtcs ({})",
                connectors.len(),
                crtcs.len()
            );
        }

        // 2. Select best connected connector (prefer DSI panel)
        let mut chosen: Option<(u32, u32, DrmModeModeInfo, Vec<u32>, bool)> = None;
        for &conn_id in &connectors {
            let mut conn = DrmModeGetConnector {
                connector_id: conn_id,
                ..Default::default()
            };
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR as _, &mut conn) } < 0 {
                continue;
            }
            if conn.connection != DRM_MODE_CONNECTED || conn.count_modes == 0 {
                continue;
            }
            let mut modes = vec![DrmModeModeInfo::default(); conn.count_modes as usize];
            let mut props = vec![0u32; conn.count_props.max(1) as usize];
            let mut prop_vals = vec![0u64; conn.count_props.max(1) as usize];
            let mut conn_encs = vec![0u32; conn.count_encoders.max(1) as usize];
            conn.modes_ptr = modes.as_mut_ptr() as u64;
            conn.props_ptr = props.as_mut_ptr() as u64;
            conn.prop_values_ptr = prop_vals.as_mut_ptr() as u64;
            conn.encoders_ptr = conn_encs.as_mut_ptr() as u64;
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR as _, &mut conn) } < 0 {
                continue;
            }
            conn_encs.truncate(conn.count_encoders as usize);
            modes.truncate(conn.count_modes as usize);
            if modes.is_empty() {
                continue;
            }
            let pref = modes
                .iter()
                .copied()
                .find(|m| (m.type_ & DRM_MODE_TYPE_PREFERRED) != 0)
                .unwrap_or(modes[0]);
            // On WQHD+ (>=1440px) panels, prefer Samsung's native FHD+ (1080px) @ 60Hz mode:
            // cuts SDE/DSC memory bandwidth by 44% (eliminates Recovery DSC slice underrun artifacts)
            // and doubles software rendering framerate while staying razor-sharp.
            let mode = if pref.hdisplay >= 1440 {
                modes
                    .iter()
                    .copied()
                    .find(|m| m.hdisplay == 1080 && m.vrefresh == 60)
                    .or_else(|| {
                        modes
                            .iter()
                            .copied()
                            .find(|m| m.hdisplay == pref.hdisplay && m.vdisplay == pref.vdisplay && m.vrefresh == 60)
                    })
                    .unwrap_or(pref)
            } else {
                modes
                    .iter()
                    .copied()
                    .find(|m| m.hdisplay == pref.hdisplay && m.vdisplay == pref.vdisplay && m.vrefresh == 60)
                    .or_else(|| {
                        modes
                            .iter()
                            .copied()
                            .find(|m| m.hdisplay == pref.hdisplay && m.vdisplay == pref.vdisplay && m.vrefresh > 0 && m.vrefresh <= 60)
                    })
                    .unwrap_or(pref)
            };
            let is_dsi = conn.connector_type == DRM_MODE_CONNECTOR_DSI;
            if is_dsi || chosen.is_none() {
                chosen = Some((conn_id, conn.encoder_id, mode, conn_encs, is_dsi));
                if is_dsi {
                    break;
                }
            }
        }

        let (connector_id, encoder_id, mode, conn_encs, _) =
            chosen.ok_or_else(|| anyhow::anyhow!("No connected DRM display connector found"))?;

        // 3. Resolve CRTC + CRTC index
        let mut crtc_id = 0u32;
        if encoder_id != 0 {
            let mut enc = DrmModeGetEncoder {
                encoder_id,
                ..Default::default()
            };
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETENCODER as _, &mut enc) } == 0
                && enc.crtc_id != 0
            {
                crtc_id = enc.crtc_id;
            }
        }
        if crtc_id == 0 {
            'enc_loop: for &eid in &conn_encs {
                let mut enc = DrmModeGetEncoder {
                    encoder_id: eid,
                    ..Default::default()
                };
                if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETENCODER as _, &mut enc) } == 0 {
                    for (idx, &cid) in crtcs.iter().enumerate() {
                        if (enc.possible_crtcs & (1 << idx)) != 0 {
                            crtc_id = cid;
                            break 'enc_loop;
                        }
                    }
                }
            }
        }
        if crtc_id == 0 {
            crtc_id = crtcs[0];
        }
        let crtc_index = crtcs.iter().position(|&c| c == crtc_id).unwrap_or(0);

        let mut cur_crtc = DrmModeCrtc {
            crtc_id,
            ..Default::default()
        };
        unsafe {
            let _ = libc::ioctl(fd, DRM_IOCTL_MODE_GETCRTC as _, &mut cur_crtc);
        }

        // 4. Find Primary Plane + FB_ID property for tear-free Atomic KMS commits
        let (primary_plane_id, plane_fb_id_prop) = Self::find_primary_plane(fd, crtc_index);

        let width = mode.hdisplay as u32;
        let height = mode.vdisplay as u32;
        if width == 0 || height == 0 {
            bail!("Invalid DRM mode geometry {}x{}", width, height);
        }

        // 5. Allocate triple-buffered dumb buffers so CPU never overwrites an active scanout buffer
        let buf0 = Self::create_dumb_buffer(fd, width, height)?;
        let buf1 = Self::create_dumb_buffer(fd, width, height)?;
        let buf2 = Self::create_dumb_buffer(fd, width, height)?;

        Ok(Self {
            file,
            connector_id,
            crtc_id,
            primary_plane_id,
            plane_fb_id_prop,
            mode,
            bufs: [buf0, buf1, buf2],
            back: 0,
            mode_set: false,
            row_buf: vec![0u32; width as usize],
            width,
            height,
            refresh_hz: mode.vrefresh,
            last_flip_mode: if primary_plane_id != 0 && plane_fb_id_prop != 0 {
                "atomic-ready"
            } else {
                "legacy"
            },
        })
    }

    fn find_primary_plane(fd: i32, crtc_index: usize) -> (u32, u32) {
        let mut pres = DrmModeGetPlaneRes::default();
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETPLANERESOURCES as _, &mut pres) } < 0
            || pres.count_planes == 0
        {
            return (0, 0);
        }
        let mut planes = vec![0u32; pres.count_planes as usize];
        pres.plane_id_ptr = planes.as_mut_ptr() as u64;
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETPLANERESOURCES as _, &mut pres) } < 0 {
            return (0, 0);
        }

        let crtc_mask = 1u32 << (crtc_index as u32);
        for &pid in &planes {
            let mut pl = DrmModeGetPlane {
                plane_id: pid,
                ..Default::default()
            };
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETPLANE as _, &mut pl) } < 0 {
                continue;
            }
            if (pl.possible_crtcs & crtc_mask) == 0 {
                continue;
            }
            // Inspect plane properties for `type == PRIMARY` and `FB_ID`
            let mut obj = DrmModeObjGetProperties {
                obj_id: pid,
                obj_type: DRM_MODE_OBJECT_PLANE,
                ..Default::default()
            };
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES as _, &mut obj) } < 0
                || obj.count_props == 0
            {
                continue;
            }
            let mut prop_ids = vec![0u32; obj.count_props as usize];
            let mut prop_vals = vec![0u64; obj.count_props as usize];
            obj.props_ptr = prop_ids.as_mut_ptr() as u64;
            obj.prop_values_ptr = prop_vals.as_mut_ptr() as u64;
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES as _, &mut obj) } < 0 {
                continue;
            }

            let mut is_primary = false;
            let mut fb_prop_id = 0u32;
            for (&prop_id, &val) in prop_ids.iter().zip(prop_vals.iter()) {
                let mut gp = DrmModeGetProperty {
                    prop_id,
                    ..Default::default()
                };
                if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETPROPERTY as _, &mut gp) } == 0 {
                    let end = gp.name.iter().position(|&b| b == 0).unwrap_or(gp.name.len());
                    let name = std::str::from_utf8(&gp.name[..end]).unwrap_or("");
                    if name == "type" && val == DRM_PLANE_TYPE_PRIMARY {
                        is_primary = true;
                    } else if name == "FB_ID" {
                        fb_prop_id = prop_id;
                    }
                }
            }
            if is_primary && fb_prop_id != 0 {
                return (pid, fb_prop_id);
            }
        }
        (0, 0)
    }

    fn create_dumb_buffer(fd: i32, width: u32, height: u32) -> Result<DumbBuffer> {
        let mut creq = DrmModeCreateDumb {
            width,
            height,
            bpp: 32,
            ..Default::default()
        };
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB as _, &mut creq) } < 0 {
            bail!("DRM_IOCTL_MODE_CREATE_DUMB failed");
        }

        let mut fb2 = DrmModeFbCmd2 {
            width,
            height,
            pixel_format: DRM_FORMAT_XRGB8888,
            ..Default::default()
        };
        fb2.handles[0] = creq.handle;
        fb2.pitches[0] = creq.pitch;
        let fb_id = if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_ADDFB2 as _, &mut fb2) } == 0 {
            fb2.fb_id
        } else {
            let mut fb1 = DrmModeFbCmd {
                width,
                height,
                pitch: creq.pitch,
                bpp: 32,
                depth: 24,
                handle: creq.handle,
                ..Default::default()
            };
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_ADDFB as _, &mut fb1) } < 0 {
                let mut dreq = DrmModeDestroyDumb { handle: creq.handle };
                unsafe {
                    let _ = libc::ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB as _, &mut dreq);
                }
                bail!("Both DRM_IOCTL_MODE_ADDFB2 and ADDFB failed");
            }
            fb1.fb_id
        };

        let mut mreq = DrmModeMapDumb {
            handle: creq.handle,
            ..Default::default()
        };
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB as _, &mut mreq) } < 0 {
            bail!("DRM_IOCTL_MODE_MAP_DUMB failed");
        }

        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                creq.size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                mreq.offset as libc::off_t,
            )
        };
        if ptr == libc::MAP_FAILED {
            bail!("DRM dumb buffer mmap failed");
        }
        unsafe {
            std::ptr::write_bytes(ptr as *mut u8, 0, creq.size as usize);
        }

        let mut prime = DrmPrimeHandle {
            handle: creq.handle,
            flags: (libc::O_CLOEXEC | libc::O_RDWR) as u32,
            fd: -1,
        };
        let dma_fd = if unsafe { libc::ioctl(fd, DRM_IOCTL_PRIME_HANDLE_TO_FD as _, &mut prime) } == 0 {
            prime.fd
        } else {
            -1
        };

        Ok(DumbBuffer {
            handle: creq.handle,
            fb_id,
            dma_fd,
            pitch: creq.pitch as usize,
            size: creq.size as usize,
            ptr: ptr as *mut u8,
        })
    }

    pub fn present(&mut self, pixmap: &Pixmap) {
        let buf = &self.bufs[self.back];
        let src = pixmap.data();
        let w = (self.width as usize).min(pixmap.width() as usize);
        let h = (self.height as usize).min(pixmap.height() as usize);
        let src_stride = (pixmap.width() as usize) * 4;

        if buf.dma_fd >= 0 {
            let mut sync = DmaBufSync {
                flags: DMA_BUF_SYNC_START | DMA_BUF_SYNC_WRITE,
            };
            unsafe {
                let _ = libc::ioctl(buf.dma_fd, DMA_BUF_IOCTL_SYNC as _, &mut sync);
            }
        }

        // Convert each row in cached RAM then burst-copy to uncached WC dumb buffer
        for y in 0..h {
            let src_row = &src[y * src_stride..y * src_stride + w * 4];
            for (x, px) in src_row.chunks_exact(4).enumerate() {
                self.row_buf[x] = 0xff00_0000
                    | ((px[0] as u32) << 16)
                    | ((px[1] as u32) << 8)
                    | (px[2] as u32);
            }
            unsafe {
                let dst_row = buf.ptr.add(y * buf.pitch) as *mut u32;
                std::ptr::copy_nonoverlapping(self.row_buf.as_ptr(), dst_row, w);
            }
        }

        if buf.dma_fd >= 0 {
            let mut sync = DmaBufSync {
                flags: DMA_BUF_SYNC_END | DMA_BUF_SYNC_WRITE,
            };
            unsafe {
                let _ = libc::ioctl(buf.dma_fd, DMA_BUF_IOCTL_SYNC as _, &mut sync);
            }
        }

        // Flush write-combining store buffers before handing fb_id to Qualcomm SDE DMA/DSC
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);

        let fd = self.file.as_raw_fd();
        let mut flipped = false;

        // Path 1: DRM Atomic Commit with DRM_MODE_PAGE_FLIP_EVENT + VSync completion wait
        // (prevents CPU from touching an active LM0/LM1 DSC scanout buffer)
        if self.mode_set && self.primary_plane_id != 0 && self.plane_fb_id_prop != 0 {
            let mut obj_ids = [self.primary_plane_id];
            let mut prop_counts = [1u32];
            let mut prop_ids = [self.plane_fb_id_prop];
            let mut prop_vals = [buf.fb_id as u64];
            let mut atomic = DrmModeAtomic {
                flags: DRM_MODE_PAGE_FLIP_EVENT,
                count_objs: 1,
                objs_ptr: obj_ids.as_mut_ptr() as u64,
                count_props_ptr: prop_counts.as_mut_ptr() as u64,
                props_ptr: prop_ids.as_mut_ptr() as u64,
                prop_values_ptr: prop_vals.as_mut_ptr() as u64,
                reserved: 0,
                user_data: buf.fb_id as u64,
            };
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_ATOMIC as _, &mut atomic) } == 0 {
                let mut pfd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut pfd, 1, 60) } > 0 {
                    let mut ev_buf = [0u8; 64];
                    let _ = unsafe {
                        libc::read(fd, ev_buf.as_mut_ptr() as *mut libc::c_void, ev_buf.len())
                    };
                }
                self.last_flip_mode = "atomic-vsync";
                flipped = true;
            }
        }

        // Path 2: Legacy VSync Page Flip
        if !flipped && self.mode_set {
            let mut pf = DrmModeCrtcPageFlip {
                crtc_id: self.crtc_id,
                fb_id: buf.fb_id,
                flags: DRM_MODE_PAGE_FLIP_EVENT,
                reserved: 0,
                user_data: buf.fb_id as u64,
            };
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_PAGE_FLIP as _, &mut pf) } == 0 {
                let mut pfd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut pfd, 1, 50) } > 0 {
                    let mut ev_buf = [0u8; 64];
                    let _ = unsafe {
                        libc::read(fd, ev_buf.as_mut_ptr() as *mut libc::c_void, ev_buf.len())
                    };
                }
                self.last_flip_mode = "page_flip";
                flipped = true;
            }
        }

        // Path 3: Initial modeset (or fallback)
        if !flipped {
            let mut conn_id = self.connector_id;
            let mut crtc = DrmModeCrtc {
                set_connectors_ptr: (&mut conn_id as *mut u32) as u64,
                count_connectors: 1,
                crtc_id: self.crtc_id,
                fb_id: buf.fb_id,
                x: 0,
                y: 0,
                gamma_size: 0,
                mode_valid: 1,
                mode: self.mode,
            };
            unsafe {
                let _ = libc::ioctl(fd, DRM_IOCTL_MODE_SETCRTC as _, &mut crtc);
                let mut dirty = DrmModeFbDirtyCmd {
                    fb_id: buf.fb_id,
                    ..Default::default()
                };
                let _ = libc::ioctl(fd, DRM_IOCTL_MODE_DIRTYFB as _, &mut dirty);
            }
            self.last_flip_mode = "setcrtc";
            self.mode_set = true;
        }
        self.back = (self.back + 1) % self.bufs.len();
    }
}

impl Drop for DrmDisplay {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        for buf in &self.bufs {
            unsafe {
                if buf.dma_fd >= 0 {
                    libc::close(buf.dma_fd);
                }
                libc::munmap(buf.ptr as *mut libc::c_void, buf.size);
                let mut fb_id = buf.fb_id;
                let _ = libc::ioctl(fd, DRM_IOCTL_MODE_RMFB as _, &mut fb_id);
                let mut dreq = DrmModeDestroyDumb { handle: buf.handle };
                let _ = libc::ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB as _, &mut dreq);
            }
        }
        unsafe {
            let _ = libc::ioctl(fd, DRM_IOCTL_DROP_MASTER as _);
        }
    }
}

// ---------------------------------------------------------------------------
// Legacy fbdev (/dev/graphics/fb0, /dev/fb0) fallback backend
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FbBitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FbVarScreeninfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: FbBitfield,
    green: FbBitfield,
    blue: FbBitfield,
    transp: FbBitfield,
    _pad: [u32; 20],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FbFixScreeninfo {
    id: [u8; 16],
    smem_start: usize,
    smem_len: u32,
    _type: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    _pad: [u8; 32],
}

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;

pub struct FbDisplay {
    _file: File,
    ptr: *mut u8,
    len: usize,
    pub width: u32,
    pub height: u32,
    stride: usize,
    bpp: usize,
    red_offset: u32,
}

impl FbDisplay {
    pub fn open() -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/graphics/fb0")
            .or_else(|_| OpenOptions::new().read(true).write(true).open("/dev/fb0"))
            .context("Unable to open /dev/graphics/fb0 or /dev/fb0")?;

        let mut vinfo = FbVarScreeninfo::default();
        let mut finfo = FbFixScreeninfo::default();
        unsafe {
            if libc::ioctl(file.as_raw_fd(), FBIOGET_VSCREENINFO as _, &mut vinfo) < 0 {
                bail!("FBIOGET_VSCREENINFO failed");
            }
            if libc::ioctl(file.as_raw_fd(), FBIOGET_FSCREENINFO as _, &mut finfo) < 0 {
                bail!("FBIOGET_FSCREENINFO failed");
            }
        }
        let len = finfo.smem_len as usize;
        if len == 0 || vinfo.xres == 0 || vinfo.yres == 0 {
            bail!("Invalid framebuffer geometry {}x{}", vinfo.xres, vinfo.yres);
        }
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            bail!("Framebuffer mmap failed");
        }
        Ok(Self {
            _file: file,
            ptr: ptr as *mut u8,
            len,
            width: vinfo.xres,
            height: vinfo.yres,
            stride: finfo.line_length as usize,
            bpp: (vinfo.bits_per_pixel / 8) as usize,
            red_offset: vinfo.red.offset,
        })
    }

    pub fn present(&mut self, pixmap: &Pixmap) {
        let src = pixmap.data();
        let w = (self.width as usize).min(pixmap.width() as usize);
        let h = (self.height as usize).min(pixmap.height() as usize);
        let is_bgra = self.red_offset == 16;
        unsafe {
            for y in 0..h {
                let dst_row = self.ptr.add(y * self.stride);
                let src_row = &src[y * (pixmap.width() as usize) * 4..];
                if self.bpp == 4 {
                    for x in 0..w {
                        let s = x * 4;
                        let d = x * 4;
                        if is_bgra {
                            *dst_row.add(d) = src_row[s + 2];
                            *dst_row.add(d + 1) = src_row[s + 1];
                            *dst_row.add(d + 2) = src_row[s];
                            *dst_row.add(d + 3) = src_row[s + 3];
                        } else {
                            *dst_row.add(d) = src_row[s];
                            *dst_row.add(d + 1) = src_row[s + 1];
                            *dst_row.add(d + 2) = src_row[s + 2];
                            *dst_row.add(d + 3) = src_row[s + 3];
                        }
                    }
                }
            }
        }
    }
}

impl Drop for FbDisplay {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.len);
        }
    }
}

// ---------------------------------------------------------------------------
// Unified Display facade + backlight helper
// ---------------------------------------------------------------------------

pub enum Display {
    Drm(DrmDisplay),
    Fb(FbDisplay),
}

impl Display {
    pub fn open() -> Result<Self> {
        let disp = match DrmDisplay::open() {
            Ok(drm) => Display::Drm(drm),
            Err(drm_err) => {
                let fb = FbDisplay::open().with_context(|| {
                    format!("DRM init failed ({drm_err:#}); fbdev fallback also failed")
                })?;
                Display::Fb(fb)
            }
        };
        set_backlight_percent(65);
        Ok(disp)
    }

    pub fn backend_name(&self) -> &'static str {
        match self {
            Display::Drm(d) => d.last_flip_mode,
            Display::Fb(_) => "fbdev",
        }
    }

    pub fn width(&self) -> u32 {
        match self {
            Display::Drm(d) => d.width,
            Display::Fb(f) => f.width,
        }
    }

    pub fn height(&self) -> u32 {
        match self {
            Display::Drm(d) => d.height,
            Display::Fb(f) => f.height,
        }
    }

    pub fn refresh_hz(&self) -> u32 {
        match self {
            Display::Drm(d) => d.refresh_hz,
            Display::Fb(_) => 60,
        }
    }

    pub fn present(&mut self, pixmap: &Pixmap) {
        match self {
            Display::Drm(d) => d.present(pixmap),
            Display::Fb(f) => f.present(pixmap),
        }
    }
}

pub fn set_backlight_percent(pct: u32) {
    let base = Path::new("/sys/class/backlight");
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        let max_path = dir.join("max_brightness");
        let cur_path = dir.join("brightness");
        let power_path = dir.join("bl_power");
        if let Ok(max_str) = std::fs::read_to_string(&max_path) {
            if let Ok(max_val) = max_str.trim().parse::<u32>() {
                if max_val > 0 {
                    if pct == 0 {
                        let _ = std::fs::write(&cur_path, "0");
                    } else {
                        let target = ((max_val as u64 * pct.min(100) as u64) / 100).max(1) as u32;
                        let _ = std::fs::write(&power_path, "0");
                        let _ = std::fs::write(&cur_path, target.to_string());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn drm_uapi_struct_sizes_match_linux_abi() {
        assert_eq!(size_of::<DrmSetClientCap>(), 16);
        assert_eq!(size_of::<DrmModeCardRes>(), 64);
        assert_eq!(size_of::<DrmModeModeInfo>(), 68);
        assert_eq!(size_of::<DrmModeGetConnector>(), 80);
        assert_eq!(size_of::<DrmModeGetEncoder>(), 20);
        assert_eq!(size_of::<DrmModeCrtc>(), 104);
        assert_eq!(size_of::<DrmModeCreateDumb>(), 32);
        assert_eq!(size_of::<DrmModeMapDumb>(), 16);
        assert_eq!(size_of::<DrmModeDestroyDumb>(), 4);
        assert_eq!(size_of::<DrmModeFbCmd>(), 28);
        assert_eq!(size_of::<DrmModeFbCmd2>(), 104);
        assert_eq!(size_of::<DrmModeFbDirtyCmd>(), 24);
        assert_eq!(size_of::<DrmModeCrtcPageFlip>(), 24);
        assert_eq!(size_of::<DrmModeGetPlaneRes>(), 16);
        assert_eq!(size_of::<DrmModeGetPlane>(), 32);
        assert_eq!(size_of::<DrmModeObjGetProperties>(), 32);
        assert_eq!(size_of::<DrmModeGetProperty>(), 64);
        assert_eq!(size_of::<DrmModeAtomic>(), 56);
        assert_eq!(size_of::<DrmPrimeHandle>(), 12);
        assert_eq!(size_of::<DmaBufSync>(), 8);
    }
}
