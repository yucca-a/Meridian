//! Clean-room Linux DRM/KMS Dual-LM Atomic + fbdev fallback display backend for Meridian.
//! Supports both Single-LM (1 plane) and Qualcomm SDE Dual-LM (2 planes: LM0 left + LM1 right)
//! atomic pipelines using Linux kernel UAPI ioctls directly (100% static musl, zero libdrm).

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
const DRM_IOCTL_MODE_DIRTYFB: libc::c_ulong = 0xc01864b1;
const DRM_IOCTL_MODE_CREATE_DUMB: libc::c_ulong = 0xc02064b2;
const DRM_IOCTL_MODE_MAP_DUMB: libc::c_ulong = 0xc01064b3;
const DRM_IOCTL_MODE_DESTROY_DUMB: libc::c_ulong = 0xc00464b4;
const DRM_IOCTL_MODE_GETPLANERESOURCES: libc::c_ulong = 0xc01064b5;
const DRM_IOCTL_MODE_GETPLANE: libc::c_ulong = 0xc02064b6;
const DRM_IOCTL_MODE_ADDFB2: libc::c_ulong = 0xc06864b8;
const DRM_IOCTL_MODE_OBJ_GETPROPERTIES: libc::c_ulong = 0xc02064b9;
const DRM_IOCTL_MODE_ATOMIC: libc::c_ulong = 0xc03864bc;
const DRM_IOCTL_MODE_CREATEPROPBLOB: libc::c_ulong = 0xc01064bd;
const DRM_IOCTL_MODE_DESTROYPROPBLOB: libc::c_ulong = 0xc00464be;

const DRM_CLIENT_CAP_UNIVERSAL_PLANES: u64 = 2;
const DRM_CLIENT_CAP_ATOMIC: u64 = 3;
const DRM_MODE_OBJECT_CRTC: u32 = 0xcccccccc;
const DRM_MODE_OBJECT_CONNECTOR: u32 = 0xc0c0c0c0;
const DRM_MODE_OBJECT_PLANE: u32 = 0xeeeeeeee;
const DRM_MODE_ATOMIC_ALLOW_MODESET: u32 = 0x400;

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

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeCreateBlob {
    data: u64,
    length: u32,
    blob_id: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeDestroyBlob {
    blob_id: u32,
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

struct DumbBuffer {
    handle: u32,
    fb_id: u32,
    dma_fd: i32,
    pitch: usize,
    size: usize,
    ptr: *mut u8,
}

#[derive(Default, Clone, Copy)]
struct AtomicPlane {
    plane_id: u32,
    prop_fb_id: u32,
    prop_crtc_id: u32,
    prop_src_x: u32,
    prop_src_y: u32,
    prop_src_w: u32,
    prop_src_h: u32,
    prop_crtc_x: u32,
    prop_crtc_y: u32,
    prop_crtc_w: u32,
    prop_crtc_h: u32,
    prop_zpos: u32,
}

fn query_obj_prop_id(fd: i32, obj_id: u32, obj_type: u32, target_name: &str) -> u32 {
    let mut obj = DrmModeObjGetProperties {
        obj_id,
        obj_type,
        ..Default::default()
    };
    if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES as _, &mut obj) } < 0
        || obj.count_props == 0
    {
        return 0;
    }
    let mut prop_ids = vec![0u32; obj.count_props as usize];
    let mut prop_vals = vec![0u64; obj.count_props as usize];
    obj.props_ptr = prop_ids.as_mut_ptr() as u64;
    obj.prop_values_ptr = prop_vals.as_mut_ptr() as u64;
    if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES as _, &mut obj) } < 0 {
        return 0;
    }
    for &pid in &prop_ids {
        let mut gp = DrmModeGetProperty {
            prop_id: pid,
            ..Default::default()
        };
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETPROPERTY as _, &mut gp) } == 0 {
            let end = gp.name.iter().position(|&b| b == 0).unwrap_or(gp.name.len());
            if &gp.name[..end] == target_name.as_bytes() {
                return pid;
            }
        }
    }
    0
}

fn connector_priority(is_dsi: bool, has_active_crtc: bool, has_encoder: bool) -> u8 {
    match (is_dsi, has_active_crtc, has_encoder) {
        (true, true, _) => 4,
        (true, false, true) => 3,
        (true, false, false) => 2,
        (false, true, _) => 1,
        (false, false, _) => 0,
    }
}

fn connector_has_active_crtc(fd: i32, encoder_id: u32) -> bool {
    if encoder_id == 0 {
        return false;
    }
    let mut enc = DrmModeGetEncoder {
        encoder_id,
        ..Default::default()
    };
    if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETENCODER as _, &mut enc) } != 0 || enc.crtc_id == 0
    {
        return false;
    }
    let mut crtc = DrmModeCrtc {
        crtc_id: enc.crtc_id,
        ..Default::default()
    };
    unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETCRTC as _, &mut crtc) == 0 && crtc.mode_valid != 0 }
}

pub struct DrmDisplay {
    file: File,
    connector_id: u32,
    crtc_id: u32,
    mode_blob_id: u32,
    conn_prop_crtc_id: u32,
    crtc_prop_mode_id: u32,
    crtc_prop_active: u32,
    planes: Vec<AtomicPlane>,
    mode: DrmModeModeInfo,
    bufs: [DumbBuffer; 2],
    back: usize,
    pipeline_ready: bool,
    row_buf: Vec<u32>,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub last_flip_mode: &'static str,
    pub last_blit_ms: f32,
    pub last_sync_ms: f32,
    pub last_flip_ms: f32,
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

        // 2. Select connected DSI connector, preferring the panel currently driven by an active
        //    bootloader CRTC (`encoder_id != 0` + `mode_valid != 0`) so dual-DSI foldables
        //    (e.g. Galaxy Z Fold6 inner 2160x1856 vs cover 968x2376) light up whichever panel
        //    is facing the user while keeping Samsung cont_splash DSC 100% intact.
        let mut chosen: Option<(u32, u32, DrmModeModeInfo, Vec<u32>, u8)> = None;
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
            // Keep native preferred mode (including native 120Hz on S23U/S24U/S25U)
            // now that Dual-LM (LM0 + LM1) Atomic KMS drives both hardware pipes cleanly.
            let mode = modes
                .iter()
                .copied()
                .find(|m| (m.type_ & DRM_MODE_TYPE_PREFERRED) != 0)
                .unwrap_or(modes[0]);
            let is_dsi = conn.connector_type == DRM_MODE_CONNECTOR_DSI;
            let has_encoder = conn.encoder_id != 0;
            let has_active_crtc = connector_has_active_crtc(fd, conn.encoder_id);
            let score = connector_priority(is_dsi, has_active_crtc, has_encoder);
            if chosen.as_ref().is_none_or(|c| score > c.4) {
                chosen = Some((conn_id, conn.encoder_id, mode, conn_encs, score));
                if score == 4 {
                    break;
                }
            }
        }

        let (connector_id, encoder_id, mode, conn_encs, _) =
            chosen.ok_or_else(|| anyhow::anyhow!("No connected DRM display connector found"))?;

        // 3. Resolve CRTC + index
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

        let width = mode.hdisplay as u32;
        let height = mode.vdisplay as u32;
        if width == 0 || height == 0 {
            bail!("Invalid DRM mode geometry {}x{}", width, height);
        }

        // 4. Create MODE_ID property blob and gather Dual-LM (2 planes for >=1440px) or Single-LM planes
        let mut blob = DrmModeCreateBlob {
            data: (&mode as *const DrmModeModeInfo) as u64,
            length: std::mem::size_of::<DrmModeModeInfo>() as u32,
            blob_id: 0,
        };
        let mode_blob_id =
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_CREATEPROPBLOB as _, &mut blob) } == 0 {
                blob.blob_id
            } else {
                0
            };

        let conn_prop_crtc_id = query_obj_prop_id(fd, connector_id, DRM_MODE_OBJECT_CONNECTOR, "CRTC_ID");
        let crtc_prop_mode_id = query_obj_prop_id(fd, crtc_id, DRM_MODE_OBJECT_CRTC, "MODE_ID");
        let crtc_prop_active = query_obj_prop_id(fd, crtc_id, DRM_MODE_OBJECT_CRTC, "ACTIVE");

        let want_lms = if width >= 1440 { 2 } else { 1 };
        let planes = Self::collect_atomic_planes(fd, crtc_index, want_lms);

        // 5. Allocate double-buffered dumb buffers
        let buf0 = Self::create_dumb_buffer(fd, width, height)?;
        let buf1 = Self::create_dumb_buffer(fd, width, height)?;

        let flip_label = if mode_blob_id != 0 && planes.len() == 2 {
            "atomic-2lm-ready"
        } else if mode_blob_id != 0 && planes.len() == 1 {
            "atomic-1lm-ready"
        } else {
            "legacy"
        };

        Ok(Self {
            file,
            connector_id,
            crtc_id,
            mode_blob_id,
            conn_prop_crtc_id,
            crtc_prop_mode_id,
            crtc_prop_active,
            planes,
            mode,
            bufs: [buf0, buf1],
            back: 0,
            pipeline_ready: false,
            row_buf: vec![0u32; width as usize],
            width,
            height,
            refresh_hz: mode.vrefresh,
            last_flip_mode: flip_label,
            last_blit_ms: 0.0,
            last_sync_ms: 0.0,
            last_flip_ms: 0.0,
        })
    }

    fn collect_atomic_planes(fd: i32, crtc_index: usize, want: usize) -> Vec<AtomicPlane> {
        let mut out = Vec::new();
        let mut pres = DrmModeGetPlaneRes::default();
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETPLANERESOURCES as _, &mut pres) } < 0
            || pres.count_planes == 0
        {
            return out;
        }
        let mut plane_ids = vec![0u32; pres.count_planes as usize];
        pres.plane_id_ptr = plane_ids.as_mut_ptr() as u64;
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETPLANERESOURCES as _, &mut pres) } < 0 {
            return out;
        }

        let crtc_mask = 1u32 << (crtc_index as u32);
        for &pid in &plane_ids {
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
            let ap = AtomicPlane {
                plane_id: pid,
                prop_fb_id: query_obj_prop_id(fd, pid, DRM_MODE_OBJECT_PLANE, "FB_ID"),
                prop_crtc_id: query_obj_prop_id(fd, pid, DRM_MODE_OBJECT_PLANE, "CRTC_ID"),
                prop_src_x: query_obj_prop_id(fd, pid, DRM_MODE_OBJECT_PLANE, "SRC_X"),
                prop_src_y: query_obj_prop_id(fd, pid, DRM_MODE_OBJECT_PLANE, "SRC_Y"),
                prop_src_w: query_obj_prop_id(fd, pid, DRM_MODE_OBJECT_PLANE, "SRC_W"),
                prop_src_h: query_obj_prop_id(fd, pid, DRM_MODE_OBJECT_PLANE, "SRC_H"),
                prop_crtc_x: query_obj_prop_id(fd, pid, DRM_MODE_OBJECT_PLANE, "CRTC_X"),
                prop_crtc_y: query_obj_prop_id(fd, pid, DRM_MODE_OBJECT_PLANE, "CRTC_Y"),
                prop_crtc_w: query_obj_prop_id(fd, pid, DRM_MODE_OBJECT_PLANE, "CRTC_W"),
                prop_crtc_h: query_obj_prop_id(fd, pid, DRM_MODE_OBJECT_PLANE, "CRTC_H"),
                prop_zpos: query_obj_prop_id(fd, pid, DRM_MODE_OBJECT_PLANE, "zpos"),
            };
            if ap.prop_fb_id != 0
                && ap.prop_crtc_id != 0
                && ap.prop_src_w != 0
                && ap.prop_crtc_w != 0
            {
                out.push(ap);
                if out.len() >= want {
                    break;
                }
            }
        }
        out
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

    fn commit_atomic_setup(&self, fb_id: u32) -> bool {
        if self.mode_blob_id == 0
            || self.conn_prop_crtc_id == 0
            || self.crtc_prop_mode_id == 0
            || self.crtc_prop_active == 0
            || self.planes.is_empty()
        {
            return false;
        }
        let num_lms = self.planes.len() as u32;
        let slice_w = self.width / num_lms;

        let mut objs: Vec<u32> = Vec::new();
        let mut counts: Vec<u32> = Vec::new();
        let mut props: Vec<u32> = Vec::new();
        let mut vals: Vec<u64> = Vec::new();

        // Connector -> CRTC_ID
        objs.push(self.connector_id);
        counts.push(1);
        props.push(self.conn_prop_crtc_id);
        vals.push(self.crtc_id as u64);

        // CRTC -> MODE_ID + ACTIVE
        objs.push(self.crtc_id);
        counts.push(2);
        props.push(self.crtc_prop_mode_id);
        vals.push(self.mode_blob_id as u64);
        props.push(self.crtc_prop_active);
        vals.push(1);

        // Planes (LM0 = 0..slice_w, LM1 = slice_w..width)
        for (idx, p) in self.planes.iter().enumerate() {
            let x_off = slice_w * (idx as u32);
            objs.push(p.plane_id);
            let mut cnt = 10u32;
            props.push(p.prop_crtc_id);
            vals.push(self.crtc_id as u64);
            props.push(p.prop_fb_id);
            vals.push(fb_id as u64);
            props.push(p.prop_src_x);
            vals.push((x_off as u64) << 16);
            props.push(p.prop_src_y);
            vals.push(0);
            props.push(p.prop_src_w);
            vals.push((slice_w as u64) << 16);
            props.push(p.prop_src_h);
            vals.push((self.height as u64) << 16);
            props.push(p.prop_crtc_x);
            vals.push(x_off as u64);
            props.push(p.prop_crtc_y);
            vals.push(0);
            props.push(p.prop_crtc_w);
            vals.push(slice_w as u64);
            props.push(p.prop_crtc_h);
            vals.push(self.height as u64);
            if p.prop_zpos != 0 {
                props.push(p.prop_zpos);
                vals.push(0);
                cnt += 1;
            }
            counts.push(cnt);
        }

        let mut atomic = DrmModeAtomic {
            flags: 0, // Fast non-modeset atomic flip on active Dual-LM pipeline
            count_objs: objs.len() as u32,
            objs_ptr: objs.as_mut_ptr() as u64,
            count_props_ptr: counts.as_mut_ptr() as u64,
            props_ptr: props.as_mut_ptr() as u64,
            prop_values_ptr: vals.as_mut_ptr() as u64,
            reserved: 0,
            user_data: 0,
        };
        if unsafe { libc::ioctl(self.file.as_raw_fd(), DRM_IOCTL_MODE_ATOMIC as _, &mut atomic) }
            == 0
        {
            return true;
        }
        atomic.flags = DRM_MODE_ATOMIC_ALLOW_MODESET;
        unsafe { libc::ioctl(self.file.as_raw_fd(), DRM_IOCTL_MODE_ATOMIC as _, &mut atomic) == 0 }
    }

    fn commit_atomic_flip(&self, fb_id: u32) -> bool {
        if self.planes.is_empty() {
            return false;
        }
        let mut objs: Vec<u32> = Vec::with_capacity(self.planes.len());
        let mut counts: Vec<u32> = Vec::with_capacity(self.planes.len());
        let mut props: Vec<u32> = Vec::with_capacity(self.planes.len());
        let mut vals: Vec<u64> = Vec::with_capacity(self.planes.len());

        for p in &self.planes {
            objs.push(p.plane_id);
            counts.push(1);
            props.push(p.prop_fb_id);
            vals.push(fb_id as u64);
        }

        let mut atomic = DrmModeAtomic {
            flags: 0, // Fast non-modeset atomic flip on active Dual-LM pipeline
            count_objs: objs.len() as u32,
            objs_ptr: objs.as_mut_ptr() as u64,
            count_props_ptr: counts.as_mut_ptr() as u64,
            props_ptr: props.as_mut_ptr() as u64,
            prop_values_ptr: vals.as_mut_ptr() as u64,
            reserved: 0,
            user_data: 0,
        };
        if unsafe { libc::ioctl(self.file.as_raw_fd(), DRM_IOCTL_MODE_ATOMIC as _, &mut atomic) }
            == 0
        {
            return true;
        }
        atomic.flags = DRM_MODE_ATOMIC_ALLOW_MODESET;
        unsafe { libc::ioctl(self.file.as_raw_fd(), DRM_IOCTL_MODE_ATOMIC as _, &mut atomic) == 0 }
    }

    /// Detach all KMS planes and power down the CRTC/DSI pipeline cleanly on screen blank
    /// (prevents SDE/DSI from holding clocks/power while screen is off).
    fn commit_atomic_blank(&mut self) -> bool {
        if self.conn_prop_crtc_id == 0
            || self.crtc_prop_mode_id == 0
            || self.crtc_prop_active == 0
            || self.planes.is_empty()
        {
            return false;
        }
        let mut objs: Vec<u32> = Vec::new();
        let mut counts: Vec<u32> = Vec::new();
        let mut props: Vec<u32> = Vec::new();
        let mut vals: Vec<u64> = Vec::new();

        // Detach connector from CRTC
        objs.push(self.connector_id);
        counts.push(1);
        props.push(self.conn_prop_crtc_id);
        vals.push(0);

        // Disable CRTC (ACTIVE=0, MODE_ID=0)
        objs.push(self.crtc_id);
        counts.push(2);
        props.push(self.crtc_prop_active);
        vals.push(0);
        props.push(self.crtc_prop_mode_id);
        vals.push(0);

        // Detach every plane (FB_ID=0, CRTC_ID=0)
        for p in &self.planes {
            objs.push(p.plane_id);
            counts.push(2);
            props.push(p.prop_fb_id);
            vals.push(0);
            props.push(p.prop_crtc_id);
            vals.push(0);
        }

        let mut atomic = DrmModeAtomic {
            flags: DRM_MODE_ATOMIC_ALLOW_MODESET,
            count_objs: objs.len() as u32,
            objs_ptr: objs.as_mut_ptr() as u64,
            count_props_ptr: counts.as_mut_ptr() as u64,
            props_ptr: props.as_mut_ptr() as u64,
            prop_values_ptr: vals.as_mut_ptr() as u64,
            reserved: 0,
            user_data: 0,
        };
        let ok = unsafe { libc::ioctl(self.file.as_raw_fd(), DRM_IOCTL_MODE_ATOMIC as _, &mut atomic) } == 0;
        if ok {
            self.pipeline_ready = false;
        }
        ok
    }

    pub fn present(&mut self, pixmap: &Pixmap) {
        let buf = &self.bufs[self.back];
        let src = pixmap.data();
        let w = (self.width as usize).min(pixmap.width() as usize);
        let h = (self.height as usize).min(pixmap.height() as usize);
        let src_stride = (pixmap.width() as usize) * 4;

        let t_sync0 = Instant::now();
        if buf.dma_fd >= 0 {
            let mut sync = DmaBufSync {
                flags: DMA_BUF_SYNC_START | DMA_BUF_SYNC_WRITE,
            };
            unsafe {
                let _ = libc::ioctl(buf.dma_fd, DMA_BUF_IOCTL_SYNC as _, &mut sync);
            }
        }
        let t_blit0 = Instant::now();

        // 4-thread parallel RGBA -> XRGB8888 row blit across ARM64 cores
        let dst_base = buf.ptr as usize;
        let dst_pitch = buf.pitch;
        let threads = 4usize.min(h.max(1));
        let rows_per_thread = (h + threads - 1) / threads;
        std::thread::scope(|s| {
            for t in 0..threads {
                let y0 = t * rows_per_thread;
                let y1 = ((t + 1) * rows_per_thread).min(h);
                if y0 >= y1 {
                    continue;
                }
                s.spawn(move || {
                    let mut local_row = vec![0u32; w];
                    for y in y0..y1 {
                        let src_row = &src[y * src_stride..y * src_stride + w * 4];
                        for (dst_px, px) in local_row.iter_mut().zip(src_row.chunks_exact(4)) {
                            *dst_px = 0xff00_0000
                                | ((px[0] as u32) << 16)
                                | ((px[1] as u32) << 8)
                                | (px[2] as u32);
                        }
                        unsafe {
                            let dst_row = (dst_base + y * dst_pitch) as *mut u32;
                            std::ptr::copy_nonoverlapping(local_row.as_ptr(), dst_row, w);
                        }
                    }
                });
            }
        });
        let _ = &self.row_buf;
        let t_blit1 = Instant::now();

        if buf.dma_fd >= 0 {
            let mut sync = DmaBufSync {
                flags: DMA_BUF_SYNC_END | DMA_BUF_SYNC_WRITE,
            };
            unsafe {
                let _ = libc::ioctl(buf.dma_fd, DMA_BUF_IOCTL_SYNC as _, &mut sync);
            }
        }
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        let t_flip0 = Instant::now();

        let fb_id = buf.fb_id;
        let ok = if !self.pipeline_ready {
            if self.commit_atomic_setup(fb_id) {
                self.pipeline_ready = true;
                self.last_flip_mode = if self.planes.len() == 2 {
                    "atomic-2lm"
                } else {
                    "atomic-1lm"
                };
                true
            } else {
                false
            }
        } else {
            self.commit_atomic_flip(fb_id)
        };

        if !ok {
            let fd = self.file.as_raw_fd();
            let mut conn_id = self.connector_id;
            let mut crtc = DrmModeCrtc {
                set_connectors_ptr: (&mut conn_id as *mut u32) as u64,
                count_connectors: 1,
                crtc_id: self.crtc_id,
                fb_id,
                x: 0,
                y: 0,
                gamma_size: 0,
                mode_valid: 1,
                mode: self.mode,
            };
            unsafe {
                let _ = libc::ioctl(fd, DRM_IOCTL_MODE_SETCRTC as _, &mut crtc);
                let mut dirty = DrmModeFbDirtyCmd {
                    fb_id,
                    ..Default::default()
                };
                let _ = libc::ioctl(fd, DRM_IOCTL_MODE_DIRTYFB as _, &mut dirty);
            }
            self.last_flip_mode = "setcrtc-fallback";
        }
        let t_flip1 = Instant::now();
        self.last_blit_ms = (t_blit1 - t_blit0).as_secs_f32() * 1000.0;
        self.last_sync_ms = ((t_blit0 - t_sync0) + (t_flip0 - t_blit1)).as_secs_f32() * 1000.0;
        self.last_flip_ms = (t_flip1 - t_flip0).as_secs_f32() * 1000.0;
        self.back = 1 - self.back;
    }
}

impl Drop for DrmDisplay {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        if self.mode_blob_id != 0 {
            let mut db = DrmModeDestroyBlob {
                blob_id: self.mode_blob_id,
            };
            unsafe {
                let _ = libc::ioctl(fd, DRM_IOCTL_MODE_DESTROYPROPBLOB as _, &mut db);
            }
        }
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
        set_backlight_percent(22);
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

    pub fn perf_breakdown(&self) -> (f32, f32, f32) {
        match self {
            Display::Drm(d) => (d.last_blit_ms, d.last_sync_ms, d.last_flip_ms),
            Display::Fb(_) => (0.0, 0.0, 0.0),
        }
    }

    pub fn set_blank(&mut self, blank: bool) -> bool {
        match self {
            Display::Drm(d) => {
                if blank {
                    d.commit_atomic_blank()
                } else {
                    d.pipeline_ready = false;
                    true
                }
            }
            Display::Fb(_) => false,
        }
    }
}

pub fn set_backlight_percent(pct: u32) {
    let base = Path::new("/sys/class/backlight");
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let has_panel0 = base.join("panel0-backlight").is_dir();
    for entry in entries.flatten() {
        let dir = entry.path();
        let fname = entry.file_name().to_string_lossy().to_string();
        // On dual-display devices (e.g. Xiaomi 17 Pro Max), keep secondary rear display off
        // and only drive the primary display (panel0-backlight).
        if has_panel0 && fname == "panel1-backlight" {
            let _ = std::fs::write(dir.join("brightness"), "0");
            let _ = std::fs::write(dir.join("bl_power"), "4");
            continue;
        }
        let max_path = dir.join("max_brightness");
        let cur_path = dir.join("brightness");
        let power_path = dir.join("bl_power");
        if let Ok(max_str) = std::fs::read_to_string(&max_path) {
            if let Ok(max_val) = max_str.trim().parse::<u32>() {
                if max_val > 0 {
                    if pct == 0 {
                        let _ = std::fs::write(&cur_path, "0");
                        let _ = std::fs::write(&power_path, "4");
                    } else {
                        // Perceptual OLED gamma curve (gamma = 2.4) so 1% hits true hardware min=1
                        // (matching Android system minimum) and 22% gives a comfortable ~17/612 indoor level.
                        let norm = (pct.clamp(1, 100) as f32) / 100.0;
                        let target = if pct <= 1 {
                            1u32
                        } else {
                            (1.0 + (max_val.saturating_sub(1) as f32) * norm.powf(2.4))
                                .round()
                                .clamp(1.0, max_val as f32) as u32
                        };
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
        assert_eq!(size_of::<DrmPrimeHandle>(), 12);
        assert_eq!(size_of::<DmaBufSync>(), 8);
        assert_eq!(size_of::<DrmModeCreateBlob>(), 16);
        assert_eq!(size_of::<DrmModeDestroyBlob>(), 4);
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
        assert_eq!(size_of::<DrmModeGetPlaneRes>(), 16);
        assert_eq!(size_of::<DrmModeGetPlane>(), 32);
        assert_eq!(size_of::<DrmModeObjGetProperties>(), 32);
        assert_eq!(size_of::<DrmModeGetProperty>(), 64);
        assert_eq!(size_of::<DrmModeAtomic>(), 56);
    }

    #[test]
    fn dual_dsi_foldable_prefers_active_bootloader_panel() {
        let inactive_dsi = connector_priority(true, false, false);
        let bound_dsi = connector_priority(true, false, true);
        let active_dsi = connector_priority(true, true, true);
        let active_hdmi = connector_priority(false, true, true);
        assert!(active_dsi > bound_dsi);
        assert!(bound_dsi > inactive_dsi);
        assert!(inactive_dsi > active_hdmi);
    }
}
