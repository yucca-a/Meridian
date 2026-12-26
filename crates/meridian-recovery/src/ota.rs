//! AOSP system/update_engine/update_metadata.proto (major 2) and
//! bootable/recovery/install/install.cpp::SetUpAbUpdateCommands.
use anyhow::{bail, ensure, Context, Result};
use prost::Message;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zip::{CompressionMethod, ZipArchive};

#[derive(Clone, Message)]
struct Manifest {
    #[prost(uint32, optional, tag = "3", default = "4096")]
    block_size: Option<u32>,
    #[prost(uint64, optional, tag = "4")]
    signatures_offset: Option<u64>,
    #[prost(uint32, tag = "12")]
    minor: u32,
    #[prost(message, repeated, tag = "13")]
    partitions: Vec<Partition>,
    #[prost(bool, tag = "16")]
    partial: bool,
}

#[derive(Clone, Message)]
struct Partition {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(bool, tag = "2")]
    postinstall: bool,
    #[prost(bytes, optional, tag = "6")]
    old: Option<Vec<u8>>,
    #[prost(message, optional, tag = "7")]
    new: Option<Info>,
    #[prost(message, repeated, tag = "8")]
    ops: Vec<Op>,
    #[prost(bool, tag = "9")]
    optional: bool,
}

#[derive(Clone, Message)]
struct Info {
    #[prost(uint64, tag = "1")]
    size: u64,
    #[prost(bytes, tag = "2")]
    hash: Vec<u8>,
}

#[derive(Clone, Message)]
struct Op {
    #[prost(int32, optional, tag = "1")]
    kind: Option<i32>,
    #[prost(uint64, tag = "2")]
    offset: u64,
    #[prost(uint64, tag = "3")]
    length: u64,
    #[prost(message, repeated, tag = "4")]
    src: Vec<Extent>,
    #[prost(message, repeated, tag = "6")]
    dst: Vec<Extent>,
    #[prost(bytes, tag = "8")]
    hash: Vec<u8>,
}

#[derive(Clone, Message)]
struct Extent {
    #[prost(uint64, optional, tag = "1")]
    start: Option<u64>,
    #[prost(uint64, tag = "2")]
    blocks: u64,
}

fn header(bytes: &[u8; 24], size: u64) -> Result<(usize, u64)> {
    ensure!(&bytes[..4] == b"CrAU", "payload 标识错误");
    ensure!(
        u64::from_be_bytes(bytes[4..12].try_into()?) == 2,
        "仅支持 CrAU v2"
    );
    let len = u64::from_be_bytes(bytes[12..20].try_into()?);
    ensure!((1..=32 * 1024 * 1024).contains(&len), "manifest 长度异常");
    let start = 24 + len + u32::from_be_bytes(bytes[20..].try_into()?) as u64;
    ensure!(start <= size, "payload 元数据截断");
    Ok((len as usize, start))
}

fn manifest(bytes: &[u8]) -> Result<Manifest> {
    let m = Manifest::decode(bytes).context("manifest 解析失败")?;
    ensure!(
        m.minor == 0
            && !m.partial
            && !m.partitions.iter().any(|p| p.old.is_some()
                || p.ops
                    .iter()
                    .any(|o| !o.src.is_empty() || matches!(o.kind, Some(2..=5 | 9..=13)))),
        "不支持增量 OTA 或部分更新"
    );
    ensure!(!m.partitions.is_empty(), "OTA 未包含分区");
    let mut names = HashSet::new();
    for p in &m.partitions {
        ensure!(
            !p.name.is_empty()
                && p.name.len() <= 80
                && p.name
                    .bytes()
                    .all(|v| v.is_ascii_alphanumeric() || v == b'_')
                && !p.name.ends_with("_a")
                && !p.name.ends_with("_b")
                && names.insert(&p.name),
            "OTA 分区名无效或重复"
        );
    }
    Ok(m)
}

pub const BUILTIN_OTA_CERT_PEM: &str = include_str!("../certs/ota.x509.pem");

const OID_SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const OID_SIGNED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
const OID_MESSAGE_DIGEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x04];
const SHA256_DIGEST_INFO_DER: &[u8] = &[
    0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
    0x05, 0x00, 0x04, 0x20,
];

#[derive(Default)]
pub(crate) struct Progress {
    base: f64,
    segment: f64,
    last_pct: u32,
}

impl Progress {
    pub(crate) fn parse(&mut self, line: &str) -> Option<u32> {
        let mut tokens = line.split_whitespace();
        let cmd = tokens.next()?;
        let n: f64 = tokens.next()?.parse().ok()?;
        if !n.is_finite() || !(0.0..=1.0).contains(&n) {
            return None;
        }
        let value = match cmd {
            "progress" => {
                self.base += self.segment;
                self.segment = n;
                self.base
            }
            "set_progress" => {
                self.base
                    + n * if self.segment > 0.0 {
                        self.segment
                    } else {
                        1.0
                    }
            }
            _ => return None,
        };
        let pct = (value * 100.0).round().clamp(0.0, 99.0) as u32;
        self.last_pct = self.last_pct.max(pct);
        Some(self.last_pct)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ZipOtaRequirements {
    pub required_cache_bytes: u64,
    pub has_dynamic_partitions_op_list: bool,
}

pub(crate) fn inspect_zip_requirements(path: &Path) -> ZipOtaRequirements {
    let Ok(file) = File::open(path) else {
        return ZipOtaRequirements::default();
    };
    let Ok(mut zip) = ZipArchive::new(file) else {
        return ZipOtaRequirements::default();
    };
    let has_dyn = zip.index_for_name("dynamic_partitions_op_list").is_some();
    let mut required_cache_bytes = 0u64;
    if let Ok(meta) = zip.by_name("META-INF/com/android/metadata") {
        let mut text = String::new();
        if meta.take(65536).read_to_string(&mut text).is_ok() {
            if let Some(val) = text
                .lines()
                .find_map(|l| l.trim().strip_prefix("ota-required-cache="))
            {
                if let Ok(n) = val.trim().parse::<u64>() {
                    required_cache_bytes = n;
                }
            }
        }
    }
    ZipOtaRequirements {
        required_cache_bytes,
        has_dynamic_partitions_op_list: has_dyn,
    }
}

// ── Pure-Rust DER / X.509 / CMS / RSA-PKCS1-v1.5 verifier ───────────────────

struct Der<'a> {
    tag: u8,
    value: &'a [u8],
    full: &'a [u8],
    rest: &'a [u8],
}

fn read_der(input: &[u8]) -> Result<Der<'_>> {
    ensure!(input.len() >= 2, "DER 数据截断");
    let tag = input[0];
    let len_byte = input[1];
    let (len, hdr) = if len_byte & 0x80 == 0 {
        (len_byte as usize, 2usize)
    } else {
        let count = (len_byte & 0x7f) as usize;
        ensure!((1..=4).contains(&count) && input.len() >= 2 + count, "DER 长度无效");
        let mut v = 0usize;
        for &b in &input[2..2 + count] {
            v = (v << 8) | (b as usize);
        }
        (v, 2 + count)
    };
    let end = hdr.checked_add(len).context("DER 长度溢出")?;
    ensure!(end <= input.len(), "DER 内容截断");
    Ok(Der {
        tag,
        value: &input[hdr..end],
        full: &input[..end],
        rest: &input[end..],
    })
}

fn der_children(mut body: &[u8]) -> Result<Vec<Der<'_>>> {
    let mut out = Vec::new();
    while !body.is_empty() {
        let item = read_der(body)?;
        body = item.rest;
        out.push(item);
    }
    Ok(out)
}

fn parse_pem_cert_der(pem: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    let mut b64 = String::new();
    let mut inside = false;
    for line in pem.lines() {
        let t = line.trim();
        if t == "-----BEGIN CERTIFICATE-----" {
            inside = true;
            continue;
        }
        if t == "-----END CERTIFICATE-----" {
            break;
        }
        if inside {
            b64.push_str(t);
        }
    }
    ensure!(!b64.is_empty(), "OTA 证书 PEM 为空");
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .context("OTA 证书 Base64 解码失败")
}

fn extract_spki_and_rsa<'a>(cert_der: &'a [u8]) -> Result<(&'a [u8], &'a [u8], &'a [u8])> {
    let cert = read_der(cert_der)?;
    ensure!(cert.tag == 0x30, "X.509 证书外层不是 SEQUENCE");
    let cert_fields = der_children(cert.value)?;
    ensure!(!cert_fields.is_empty() && cert_fields[0].tag == 0x30, "缺少 TBSCertificate");
    let tbs_fields = der_children(cert_fields[0].value)?;
    let offset = if tbs_fields.first().is_some_and(|f| f.tag == 0xa0) { 1 } else { 0 };
    ensure!(tbs_fields.len() > offset + 5, "TBSCertificate 字段不足");
    let spki = &tbs_fields[offset + 5];
    ensure!(spki.tag == 0x30, "SubjectPublicKeyInfo 不是 SEQUENCE");
    let spki_fields = der_children(spki.value)?;
    ensure!(spki_fields.len() >= 2 && spki_fields[1].tag == 0x03, "缺少 RSA BIT STRING");
    let bits = spki_fields[1].value;
    ensure!(bits.len() > 1 && bits[0] == 0, "RSA 公钥 BIT STRING 无效");
    let rsa_seq = read_der(&bits[1..])?;
    ensure!(rsa_seq.tag == 0x30, "RSA 公钥不是 SEQUENCE");
    let rsa_fields = der_children(rsa_seq.value)?;
    ensure!(rsa_fields.len() == 2 && rsa_fields[0].tag == 0x02 && rsa_fields[1].tag == 0x02, "RSA 参数无效");
    let mut n = rsa_fields[0].value;
    while n.len() > 1 && n[0] == 0 {
        n = &n[1..];
    }
    let mut e = rsa_fields[1].value;
    while e.len() > 1 && e[0] == 0 {
        e = &e[1..];
    }
    ensure!(!n.is_empty() && !e.is_empty(), "RSA 模数或指数为空");
    Ok((spki.full, n, e))
}

#[derive(Clone)]
struct BigUint {
    // Little-endian 32-bit limbs
    limbs: Vec<u32>,
}

impl BigUint {
    fn from_be_bytes(bytes: &[u8]) -> Self {
        let mut limbs = Vec::new();
        let mut i = bytes.len();
        while i > 0 {
            let start = i.saturating_sub(4);
            let mut val = 0u32;
            for &b in &bytes[start..i] {
                val = (val << 8) | (b as u32);
            }
            limbs.push(val);
            i = start;
        }
        let mut v = Self { limbs };
        v.trim();
        v
    }

    fn to_be_bytes_fixed(&self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for (idx, &limb) in self.limbs.iter().enumerate() {
            let bytes = limb.to_le_bytes();
            for (bi, &b) in bytes.iter().enumerate() {
                let pos = idx * 4 + bi;
                if pos < len {
                    out[len - 1 - pos] = b;
                }
            }
        }
        out
    }

    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    fn cmp_slice(a: &[u32], b: &[u32]) -> std::cmp::Ordering {
        let al = a.iter().rposition(|&x| x != 0).map_or(0, |i| i + 1);
        let bl = b.iter().rposition(|&x| x != 0).map_or(0, |i| i + 1);
        if al != bl {
            return al.cmp(&bl);
        }
        for i in (0..al).rev() {
            if a[i] != b[i] {
                return a[i].cmp(&b[i]);
            }
        }
        std::cmp::Ordering::Equal
    }

    fn sub_assign(&mut self, rhs: &BigUint) {
        let mut borrow = 0i64;
        for i in 0..self.limbs.len() {
            let a = self.limbs[i] as i64;
            let b = rhs.limbs.get(i).copied().unwrap_or(0) as i64;
            let mut diff = a - b - borrow;
            if diff < 0 {
                diff += 1i64 << 32;
                borrow = 1;
            } else {
                borrow = 0;
            }
            self.limbs[i] = diff as u32;
        }
        self.trim();
    }

    fn rem_mod(&self, modulus: &BigUint) -> BigUint {
        if Self::cmp_slice(&self.limbs, &modulus.limbs) == std::cmp::Ordering::Less {
            return self.clone();
        }
        let mut rem = BigUint { limbs: Vec::new() };
        let total_bits = self.limbs.len() * 32;
        for bit_idx in (0..total_bits).rev() {
            let bit = (self.limbs[bit_idx / 32] >> (bit_idx % 32)) & 1;
            // rem = (rem << 1) | bit
            let mut carry = bit;
            for limb in &mut rem.limbs {
                let next = (*limb >> 31) & 1;
                *limb = (*limb << 1) | carry;
                carry = next;
            }
            if carry != 0 {
                rem.limbs.push(carry);
            }
            if Self::cmp_slice(&rem.limbs, &modulus.limbs) != std::cmp::Ordering::Less {
                rem.sub_assign(modulus);
            }
        }
        rem.trim();
        rem
    }

    fn mul_mod(a: &BigUint, b: &BigUint, modulus: &BigUint) -> BigUint {
        let mut prod = vec![0u32; a.limbs.len() + b.limbs.len()];
        for (i, &av) in a.limbs.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &bv) in b.limbs.iter().enumerate() {
                let cur = prod[i + j] as u64 + (av as u64) * (bv as u64) + carry;
                prod[i + j] = cur as u32;
                carry = cur >> 32;
            }
            let mut k = i + b.limbs.len();
            while carry > 0 {
                let cur = prod[k] as u64 + carry;
                prod[k] = cur as u32;
                carry = cur >> 32;
                k += 1;
            }
        }
        let mut p = BigUint { limbs: prod };
        p.trim();
        p.rem_mod(modulus)
    }

    fn modpow(base: &BigUint, exp_be: &[u8], modulus: &BigUint) -> BigUint {
        let mut result = BigUint { limbs: vec![1] };
        let mut b = base.rem_mod(modulus);
        for &byte in exp_be.iter().rev() {
            for bit in 0..8 {
                if (byte >> bit) & 1 == 1 {
                    result = Self::mul_mod(&result, &b, modulus);
                }
                b = Self::mul_mod(&b, &b, modulus);
            }
        }
        result
    }
}

fn verify_rsa_pkcs1_sha256(sig: &[u8], digest: &[u8; 32], n_be: &[u8], e_be: &[u8]) -> Result<()> {
    let k = n_be.len();
    ensure!(k >= 128 && sig.len() == k, "RSA 签名长度与公钥模数不匹配");
    let modulus = BigUint::from_be_bytes(n_be);
    let sig_int = BigUint::from_be_bytes(sig);
    ensure!(
        BigUint::cmp_slice(&sig_int.limbs, &modulus.limbs) == std::cmp::Ordering::Less,
        "RSA 签名超出模数范围"
    );
    let em = BigUint::modpow(&sig_int, e_be, &modulus).to_be_bytes_fixed(k);
    ensure!(em.len() == k && em[0] == 0x00 && em[1] == 0x01, "PKCS#1 v1.5 填充头无效");
    let t_len = SHA256_DIGEST_INFO_DER.len() + digest.len();
    ensure!(k >= t_len + 11, "RSA 密钥长度不足以校验 SHA-256");
    let ps_end = k - t_len - 1;
    ensure!(
        em[2..ps_end].iter().all(|&b| b == 0xff) && em[ps_end] == 0x00,
        "PKCS#1 v1.5 填充无效"
    );
    let mut expected = Vec::with_capacity(t_len);
    expected.extend_from_slice(SHA256_DIGEST_INFO_DER);
    expected.extend_from_slice(digest);
    ensure!(&em[ps_end + 1..] == expected.as_slice(), "RSA 签名摘要不匹配");
    Ok(())
}

fn verify_cms_signature(cms_der: &[u8], signed_sha256: &[u8; 32], cert_pem: &str) -> Result<()> {
    let trusted_der = parse_pem_cert_der(cert_pem)?;
    let (trusted_spki, n_be, e_be) = extract_spki_and_rsa(&trusted_der)?;

    let ci = read_der(cms_der)?;
    ensure!(ci.tag == 0x30, "CMS ContentInfo 不是 SEQUENCE");
    let ci_fields = der_children(ci.value)?;
    ensure!(
        ci_fields.len() >= 2 && ci_fields[0].tag == 0x06 && ci_fields[0].value == OID_SIGNED_DATA,
        "CMS 不是 SignedData"
    );
    ensure!(ci_fields[1].tag == 0xa0, "CMS 缺少 SignedData 内容");
    let sd = read_der(ci_fields[1].value)?;
    ensure!(sd.tag == 0x30, "CMS SignedData 不是 SEQUENCE");
    let sd_fields = der_children(sd.value)?;

    let mut embedded_cert_matched = false;
    let mut signer_infos_opt = None;
    for field in &sd_fields {
        match field.tag {
            0xa0 => {
                for cert in der_children(field.value)? {
                    if cert.tag == 0x30 {
                        if let Ok((spki, _, _)) = extract_spki_and_rsa(cert.full) {
                            if spki == trusted_spki {
                                embedded_cert_matched = true;
                            }
                        }
                    }
                }
            }
            0x31 => signer_infos_opt = Some(field),
            _ => {}
        }
    }
    ensure!(embedded_cert_matched, "OTA 包签名证书与内置 ota.x509.pem 不匹配");
    let signer_infos = der_children(signer_infos_opt.context("CMS 缺少 SignerInfos")?.value)?;
    ensure!(!signer_infos.is_empty(), "CMS SignerInfos 为空");

    let si = &signer_infos[0];
    ensure!(si.tag == 0x30, "CMS SignerInfo 不是 SEQUENCE");
    let si_fields = der_children(si.value)?;
    ensure!(si_fields.len() >= 5, "CMS SignerInfo 字段不足");
    // version(0), sid(1), digestAlgorithm(2), [signedAttrs(0xa0)], signatureAlgorithm, signature(0x04)
    let digest_alg = der_children(si_fields[2].value)?;
    ensure!(
        !digest_alg.is_empty() && digest_alg[0].tag == 0x06 && digest_alg[0].value == OID_SHA256,
        "仅支持 SHA-256 CMS 签名"
    );

    let mut idx = 3;
    let mut target_digest = *signed_sha256;
    if si_fields.get(idx).is_some_and(|f| f.tag == 0xa0) {
        let attrs_raw = si_fields[idx].value;
        let attrs = der_children(attrs_raw)?;
        let mut msg_digest_ok = false;
        for attr in &attrs {
            if attr.tag != 0x30 {
                continue;
            }
            let af = der_children(attr.value)?;
            if af.len() == 2 && af[0].tag == 0x06 && af[0].value == OID_MESSAGE_DIGEST && af[1].tag == 0x31 {
                let vals = der_children(af[1].value)?;
                if vals.len() == 1 && vals[0].tag == 0x04 && vals[0].value == signed_sha256 {
                    msg_digest_ok = true;
                }
            }
        }
        ensure!(msg_digest_ok, "CMS signedAttrs messageDigest 与包内容不匹配");
        let mut retagged = Vec::with_capacity(si_fields[idx].full.len());
        retagged.push(0x31);
        retagged.extend_from_slice(&si_fields[idx].full[1..]);
        target_digest = Sha256::digest(&retagged).into();
        idx += 1;
    }

    ensure!(si_fields.len() > idx + 1 && si_fields[idx + 1].tag == 0x04, "CMS 缺少 signature 字段");
    let signature = si_fields[idx + 1].value;
    verify_rsa_pkcs1_sha256(signature, &target_digest, n_be, e_be)
}

/// Verify an OTA ZIP's optional SHA-256 and Android whole-file CMS signature against `cert_pem`.
pub fn verify_ota_package(
    path: &Path,
    expected_sha256: Option<&str>,
    cert_pem: &str,
    on_progress: &mut dyn FnMut(u32),
) -> Result<String> {
    if let Some(exp) = expected_sha256 {
        ensure!(
            exp.len() == 64 && exp.bytes().all(|b| b.is_ascii_hexdigit()),
            "OTA SHA-256 格式无效"
        );
    }
    let mut file = File::open(path).with_context(|| format!("无法打开 OTA 包: {}", path.display()))?;
    let file_len = file.metadata()?.len();
    ensure!(file_len >= 28, "OTA 文件过小，缺少 ZIP 签名尾");

    let tail_len = file_len.min(65557) as usize;
    file.seek(SeekFrom::Start(file_len - tail_len as u64))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)?;

    let footer = &tail[tail_len - 6..];
    let sig_start = u16::from_le_bytes([footer[0], footer[1]]) as usize;
    ensure!(&footer[2..4] == b"\xff\xff", "OTA 包缺少 Android 整包签名尾");
    let comment_size = u16::from_le_bytes([footer[4], footer[5]]) as usize;
    ensure!(
        sig_start > 6 && sig_start <= comment_size && (comment_size + 22) as u64 <= file_len,
        "OTA 签名尾长度无效"
    );
    let eocd_rel = tail_len.checked_sub(comment_size + 22).context("EOCD 偏移越界")?;
    ensure!(&tail[eocd_rel..eocd_rel + 4] == b"PK\x05\x06", "ZIP EOCD 校验失败");
    let recorded_comment_len = u16::from_le_bytes([tail[eocd_rel + 20], tail[eocd_rel + 21]]) as usize;
    ensure!(recorded_comment_len == comment_size, "ZIP 注释长度不一致");
    let comment = &tail[eocd_rel + 22..];
    ensure!(
        !comment.windows(4).any(|w| w == b"PK\x05\x06"),
        "ZIP 签名注释包含歧义 EOCD"
    );
    let cms_start = tail_len - sig_start;
    let cms_end = tail_len - 6;
    let cms_der = &tail[cms_start..cms_end];

    let signed_len = file_len - comment_size as u64 - 2;
    file.rewind()?;
    let mut whole_hasher = Sha256::new();
    let mut signed_hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut read_total = 0u64;
    let mut last_pct = 0u32;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        whole_hasher.update(&buf[..n]);
        if read_total < signed_len {
            let take = ((signed_len - read_total) as usize).min(n);
            signed_hasher.update(&buf[..take]);
        }
        read_total += n as u64;
        let pct = ((read_total as u128 * 100) / (file_len.max(1) as u128)).min(100) as u32;
        if pct != last_pct {
            last_pct = pct;
            on_progress(pct);
        }
    }
    let whole_hex: String = whole_hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if let Some(exp) = expected_sha256 {
        ensure!(
            whole_hex.eq_ignore_ascii_case(exp),
            "OTA 包 SHA-256 校验失败（期望 {exp}，实际 {whole_hex}）"
        );
    }
    let signed_digest: [u8; 32] = signed_hasher.finalize().into();
    verify_cms_signature(cms_der, &signed_digest, cert_pem)?;
    Ok(whole_hex)
}

// ── Unattended boot OTA trigger parsing & atomic claiming ───────────────────

#[derive(Debug, Clone)]
pub struct UnattendedOtaJob {
    pub zip_path: PathBuf,
    pub sha256: Option<String>,
    pub wipe_cache: bool,
    pub claimed_trigger: PathBuf,
}

fn json_skip_ws(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t' | b'\r' | b'\n') {
        *i += 1;
    }
}

fn json_parse_string(bytes: &[u8], i: &mut usize) -> Result<String> {
    ensure!(bytes.get(*i) == Some(&b'"'), "JSON 字符串起始缺少引号");
    *i += 1;
    let mut out = String::new();
    while *i < bytes.len() {
        let ch = bytes[*i];
        *i += 1;
        match ch {
            b'"' => return Ok(out),
            b'\\' => {
                ensure!(*i < bytes.len(), "JSON 转义截断");
                let esc = bytes[*i];
                *i += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        ensure!(*i + 4 <= bytes.len(), "JSON \\u 转义截断");
                        let hex = std::str::from_utf8(&bytes[*i..*i + 4])?;
                        let code = u32::from_str_radix(hex, 16)?;
                        if let Some(c) = char::from_u32(code) {
                            out.push(c);
                        }
                        *i += 4;
                    }
                    _ => bail!("不支持的 JSON 转义字符"),
                }
            }
            _ => {
                // Handle UTF-8 byte sequence cleanly
                let start = *i - 1;
                while *i < bytes.len() && (bytes[*i] & 0xc0) == 0x80 {
                    *i += 1;
                }
                out.push_str(std::str::from_utf8(&bytes[start..*i]).context("JSON UTF-8 无效")?);
            }
        }
    }
    bail!("JSON 字符串未闭合")
}

fn json_skip_value(bytes: &[u8], i: &mut usize) -> Result<()> {
    json_skip_ws(bytes, i);
    ensure!(*i < bytes.len(), "JSON 值截断");
    match bytes[*i] {
        b'"' => {
            let _ = json_parse_string(bytes, i)?;
        }
        b'{' => {
            *i += 1;
            json_skip_ws(bytes, i);
            if bytes.get(*i) == Some(&b'}') {
                *i += 1;
                return Ok(());
            }
            loop {
                json_skip_ws(bytes, i);
                let _ = json_parse_string(bytes, i)?;
                json_skip_ws(bytes, i);
                ensure!(bytes.get(*i) == Some(&b':'), "JSON 对象缺少冒号");
                *i += 1;
                json_skip_value(bytes, i)?;
                json_skip_ws(bytes, i);
                match bytes.get(*i) {
                    Some(b',') => *i += 1,
                    Some(b'}') => {
                        *i += 1;
                        return Ok(());
                    }
                    _ => bail!("JSON 对象分隔符错误"),
                }
            }
        }
        b'[' => {
            *i += 1;
            json_skip_ws(bytes, i);
            if bytes.get(*i) == Some(&b']') {
                *i += 1;
                return Ok(());
            }
            loop {
                json_skip_value(bytes, i)?;
                json_skip_ws(bytes, i);
                match bytes.get(*i) {
                    Some(b',') => *i += 1,
                    Some(b']') => {
                        *i += 1;
                        return Ok(());
                    }
                    _ => bail!("JSON 数组分隔符错误"),
                }
            }
        }
        _ => {
            while *i < bytes.len() && !matches!(bytes[*i], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                *i += 1;
            }
        }
    }
    Ok(())
}

pub fn parse_meridian_ota_json(raw: &str) -> Result<(PathBuf, Option<String>, bool)> {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    json_skip_ws(bytes, &mut i);
    ensure!(bytes.get(i) == Some(&b'{'), "meridian_ota.json 必须是 JSON 对象");
    i += 1;
    let mut zip_path: Option<String> = None;
    let mut sha256: Option<String> = None;
    let mut wipe_cache = false;

    json_skip_ws(bytes, &mut i);
    if bytes.get(i) != Some(&b'}') {
        loop {
            json_skip_ws(bytes, &mut i);
            let key = json_parse_string(bytes, &mut i)?;
            json_skip_ws(bytes, &mut i);
            ensure!(bytes.get(i) == Some(&b':'), "meridian_ota.json 缺少冒号");
            i += 1;
            json_skip_ws(bytes, &mut i);
            match key.as_str() {
                "zip_path" => {
                    zip_path = Some(json_parse_string(bytes, &mut i)?);
                }
                "sha256" => {
                    if bytes[i..].starts_with(b"null") {
                        i += 4;
                    } else {
                        sha256 = Some(json_parse_string(bytes, &mut i)?);
                    }
                }
                "wipe_cache" => {
                    if bytes[i..].starts_with(b"true") {
                        wipe_cache = true;
                        i += 4;
                    } else if bytes[i..].starts_with(b"false") {
                        wipe_cache = false;
                        i += 5;
                    } else {
                        bail!("meridian_ota.json 的 wipe_cache 必须是布尔值");
                    }
                }
                _ => json_skip_value(bytes, &mut i)?,
            }
            json_skip_ws(bytes, &mut i);
            match bytes.get(i) {
                Some(b',') => i += 1,
                Some(b'}') => {
                    break;
                }
                _ => bail!("meridian_ota.json 格式无效"),
            }
        }
    }
    let zp = zip_path.context("meridian_ota.json 缺少 zip_path")?;
    let p = PathBuf::from(&zp);
    ensure!(!zp.is_empty() && p.is_absolute(), "zip_path 必须是绝对路径");
    let sha = sha256.context("meridian_ota.json 缺少 sha256")?;
    ensure!(
        sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "meridian_ota.json 的 sha256 必须是 64 位十六进制"
    );
    Ok((p, Some(sha.to_lowercase()), wipe_cache))
}

pub fn parse_openrecoveryscript(raw: &str) -> Result<Option<(PathBuf, Option<String>, bool)>> {
    let mut install_path: Option<PathBuf> = None;
    let mut wipe_cache = false;
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let low = t.to_ascii_lowercase();
        if low.starts_with("wipe data") || low.starts_with("format data") {
            bail!("安全策略拒绝无人值守脚本执行 Data 清除命令: {t}");
        }
        if let Some(rest) = t.strip_prefix("install ") {
            let trimmed = rest.trim().trim_matches('"').trim_matches('\'');
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                ensure!(p.is_absolute(), "openrecoveryscript install 路径必须是绝对路径");
                install_path = Some(p);
            }
        } else if low == "wipe cache" || low == "wipe dalvik" || low == "wipe dalvik/cache" {
            wipe_cache = true;
        }
    }
    let Some(zp) = install_path else {
        return Ok(None);
    };
    let mut sha256 = None;
    let sidecar = PathBuf::from(format!("{}.sha256", zp.display()));
    if let Ok(text) = std::fs::read_to_string(&sidecar) {
        if let Some(tok) = text.split_whitespace().next() {
            if tok.len() == 64 && tok.bytes().all(|b| b.is_ascii_hexdigit()) {
                sha256 = Some(tok.to_lowercase());
            }
        }
    }
    Ok(Some((zp, sha256, wipe_cache)))
}

/// Atomically claim and remove/rename an unattended OTA trigger file before parsing
/// so any crash, bad JSON, or power loss can never cause an infinite recovery bootloop.
pub fn claim_unattended_trigger_in(recovery_dirs: &[&Path]) -> Option<Result<UnattendedOtaJob>> {
    for dir in recovery_dirs {
        for (name, is_json) in [("meridian_ota.json", true), ("openrecoveryscript", false)] {
            let trigger = dir.join(name);
            if !trigger.is_file() {
                continue;
            }
            let claimed = dir.join(format!("{name}.claimed"));
            let _ = std::fs::remove_file(&claimed);
            let raw = match std::fs::read_to_string(&trigger) {
                Ok(s) => s,
                Err(e) => {
                    let _ = std::fs::remove_file(&trigger);
                    let _ = Command::new("sync").status();
                    return Some(Err(anyhow::anyhow!("读取 {} 失败: {e}", trigger.display())));
                }
            };
            if std::fs::rename(&trigger, &claimed).is_err() {
                let _ = std::fs::remove_file(&trigger);
            }
            let _ = Command::new("sync").status();

            let parsed = if is_json {
                parse_meridian_ota_json(&raw).map(Some)
            } else {
                parse_openrecoveryscript(&raw)
            };
            return match parsed {
                Ok(Some((zip_path, sha256, wipe_cache))) => Some(Ok(UnattendedOtaJob {
                    zip_path,
                    sha256,
                    wipe_cache,
                    claimed_trigger: claimed,
                })),
                Ok(None) => None,
                Err(e) => Some(Err(e)),
            };
        }
    }
    None
}

pub fn tool(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    ["/system/bin", "/sbin", "/system/xbin", "/bin"]
        .into_iter()
        .map(PathBuf::from)
        .chain(std::env::split_paths(&path).filter(|p| p.is_absolute()))
        .map(|dir| dir.join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

    // Existing Progress struct is defined at the top of this module.

fn engine(
    bin: &Path,
    path: &Path,
    offset: u64,
    props: &str,
    emit: &mut dyn FnMut(String),
) -> Result<()> {
    emit("[OTA] 使用 update_engine_sideload，槽位切换由系统引擎管理".into());
    let mut child = Command::new(bin)
        .arg(format!("--payload=file://{}", path.display()))
        .arg(format!("--offset={offset}"))
        .arg(format!("--headers={props}"))
        .arg("--status_fd=1")
        .stdout(Stdio::piped())
        .spawn()?;
    let mut progress = Progress::default();
    let reader = BufReader::new(child.stdout.take().unwrap());
    for line in reader.lines().map_while(Result::ok) {
        if let Some(n) = progress.parse(&line) {
            emit(format!("[进度] {n}%"));
        } else if let Some(text) = line.strip_prefix("ui_print ") {
            emit(text.to_owned());
        }
    }
    let code = child.wait()?;
    ensure!(
        code.success(),
        "update_engine_sideload 失败 ({code})，已停止"
    );
    Ok(())
}

fn digest(mut input: impl Read, len: u64) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    ensure!(
        io::copy(&mut input.by_ref().take(len), &mut hash)? == len,
        "数据截断"
    );
    Ok(hash.finalize().into())
}

fn check_plan(part: &Partition, block: u64, available: u64) -> Result<&Info> {
    let info = part.new.as_ref().context("缺少新分区信息")?;
    ensure!(
        info.hash.len() == 32 && info.size > 0,
        "缺少分区大小或 SHA-256"
    );
    ensure!(
        !part.postinstall || part.optional,
        "需要 update_engine 执行 postinstall"
    );
    let mut spans = Vec::new();
    for op in &part.ops {
        ensure!(
            matches!(op.kind, Some(0 | 1 | 6 | 8)),
            "不支持的 OTA 操作 {:?}",
            op.kind
        );
        ensure!(!op.dst.is_empty(), "缺少写入范围");
        let mut total = 0u64;
        for e in &op.dst {
            let start = e.start.context("缺少起始块")?;
            let end = start.checked_add(e.blocks).context("块范围溢出")?;
            ensure!(e.blocks > 0 && end <= info.size / block, "块范围越界");
            spans.push((start, end));
            total = total
                .checked_add(e.blocks * block)
                .context("数据长度溢出")?;
        }
        if op.kind == Some(6) {
            ensure!(op.length == 0, "ZERO 长度错误");
        } else {
            ensure!(
                op.length > 0
                    && op
                        .offset
                        .checked_add(op.length)
                        .is_some_and(|n| n <= available),
                "OTA 数据越界"
            );
            ensure!(op.kind != Some(0) || total == op.length, "REPLACE 长度错误");
        }
    }
    spans.sort_unstable();
    let mut next = 0;
    for (start, end) in spans {
        ensure!(start == next, "目标块重叠或缺失");
        next = end;
    }
    ensure!(next * block == info.size, "分区数据不完整");
    Ok(info)
}

fn apply_op(
    src: &mut (impl Seek + Read),
    base: u64,
    block: u64,
    op: &Op,
    dst: &mut (impl Seek + Write),
) -> Result<()> {
    let mut input: Box<dyn Read + '_> = if op.kind == Some(6) {
        Box::new(io::repeat(0))
    } else {
        let pos = base.checked_add(op.offset).context("数据偏移溢出")?;
        src.seek(SeekFrom::Start(pos))?;
        if !op.hash.is_empty() {
            ensure!(
                digest(&mut *src, op.length)?.as_slice() == op.hash,
                "数据块 SHA-256 不匹配"
            );
            src.seek(SeekFrom::Start(pos))?;
        }
        let data = src.take(op.length);
        match op.kind {
            Some(0) => Box::new(data),
            Some(1) => Box::new(bzip2::read::BzDecoder::new(data)),
            Some(8) => Box::new(lzma_rust2::XzReader::new_mem_limit(data, false, 128 * 1024)),
            _ => bail!("不支持的 OTA 操作"),
        }
    };
    for e in &op.dst {
        dst.seek(SeekFrom::Start(e.start.context("缺少起始块")? * block))?;
        let len = e.blocks * block;
        ensure!(
            io::copy(&mut input.by_ref().take(len), dst)? == len,
            "解压数据截断"
        );
    }
    ensure!(
        op.kind == Some(6) || input.read(&mut [0])? == 0,
        "解压数据超出目标范围"
    );
    Ok(())
}

fn fallback(
    src: &mut File,
    m: &Manifest,
    base: u64,
    available: u64,
    slot: &str,
    emit: &mut dyn FnMut(String),
) -> Result<()> {
    let block = m.block_size() as u64;
    ensure!(
        block.is_power_of_two() && (512..=65536).contains(&block),
        "块大小错误"
    );
    let mut targets = Vec::new();
    let mut devices = HashSet::new();
    let mut total = 0u64;
    let active = if slot == "_a" { "_b" } else { "_a" };
    // Never use the image picker's unslotted fallback. Open and size ALL pairs before writing.
    for p in &m.partitions {
        let info =
            check_plan(p, block, available).with_context(|| format!("{} 操作检查失败", p.name))?;
        let prefix = format!("/dev/block/by-name/{}", p.name);
        let current = std::fs::metadata(format!("{prefix}{active}")).with_context(|| {
            format!(
                "缺少 {}{active}，动态分区请使用 update_engine_sideload",
                p.name
            )
        })?;
        let mut dst = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("{prefix}{slot}"))
            .with_context(|| format!("无法打开 {}{slot}，未写入任何分区", p.name))?;
        let target = dst.metadata()?;
        ensure!(
            current.file_type().is_block_device()
                && target.file_type().is_block_device()
                && devices.insert(current.rdev())
                && devices.insert(target.rdev()),
            "槽位节点重复或无效"
        );
        ensure!(
            dst.seek(SeekFrom::End(0))? >= info.size,
            "{}{slot} 空间不足",
            p.name
        );
        total = total.checked_add(info.size).context("OTA 大小溢出")?;
        targets.push((dst, info));
    }
    let mut written = 0;
    let mut last = 0;
    for (p, (mut dst, info)) in m.partitions.iter().zip(targets) {
        emit(format!("[OTA] 正在写入 {}{slot}", p.name));
        for op in &p.ops {
            apply_op(src, base, block, op, &mut dst)?;
            written += op.dst.iter().map(|e| e.blocks * block).sum::<u64>();
            let pct = (written as u128 * 99 / total as u128) as u32;
            if pct > last {
                emit(format!("[进度] {pct}%"));
                last = pct;
            }
        }
        dst.sync_all()?;
        dst.rewind()?;
        ensure!(
            digest(dst, info.size)?.as_slice() == info.hash,
            "{} 回读校验失败，请勿切槽",
            p.name
        );
    }
    emit(format!("[OTA] 校验完成，请在重启页切换至槽位 {slot}"));
    Ok(())
}

pub fn try_flash(path: &Path, emit: &mut dyn FnMut(String)) -> Result<bool> {
    use base64::Engine;
    let mut zip = ZipArchive::new(File::open(path)?)?;
    if zip.index_for_name("payload.bin").is_none()
        && zip.index_for_name("payload_properties.txt").is_none()
    {
        return Ok(false);
    }
    let metadata = "META-INF/com/android/metadata";
    if zip.index_for_name(metadata).is_some() {
        let mut text = String::new();
        zip.by_name(metadata)?
            .take(65537)
            .read_to_string(&mut text)?;
        ensure!(text.len() <= 65536, "OTA 元数据过长");
        if let Some(names) = text.lines().find_map(|s| s.strip_prefix("pre-device=")) {
            let output = Command::new("getprop").arg("ro.product.device").output()?;
            let device = String::from_utf8_lossy(&output.stdout);
            ensure!(
                !device.trim().is_empty() && names.split('|').any(|v| v == device.trim()),
                "OTA 目标机型不匹配 ({names})"
            );
        }
    }
    let mut props = String::new();
    zip.by_name("payload_properties.txt")
        .context("缺少 payload_properties.txt")?
        .take(65537)
        .read_to_string(&mut props)?;
    ensure!(
        !props.trim().is_empty() && props.len() <= 65536,
        "OTA 属性无效"
    );
    let (offset, size) = {
        let file = zip.by_name("payload.bin").context("缺少 payload.bin")?;
        ensure!(
            file.compression() == CompressionMethod::Stored
                && file.size() == file.compressed_size(),
            "payload.bin 必须以 ZIP 存储模式打包"
        );
        (file.data_start(), file.size())
    };
    let mut src = zip.into_inner();
    ensure!(
        offset
            .checked_add(size)
            .is_some_and(|end| end <= src.metadata().map_or(0, |s| s.len())),
        "payload 截断"
    );
    src.seek(SeekFrom::Start(offset))?;
    let mut bytes = [0; 24];
    src.read_exact(&mut bytes)?;
    let (len, start) = header(&bytes, size)?;
    let mut buf = vec![0; len];
    src.read_exact(&mut buf)?;
    let m = manifest(&buf)?;
    let (running, slot) = match super::ab::current_slot_suffix().as_deref() {
        Some("_a") => ("_a", "_b"),
        Some("_b") => ("_b", "_a"),
        _ => bail!("非 A/B 设备或当前槽位未知，已拒绝写入"),
    };
    if super::ab::check_slot_state()? == Some(slot) {
        emit(format!("[OTA] 注意：BCB 下次启动已指向目标槽位 {slot}"));
    }
    emit(format!("[OTA] A/B 整包，当前运行 {running} -> 目标槽位 {slot}"));
    if let Some(bin) = tool("update_engine_sideload") {
        let (unmapped, remaining) = super::lp_dm::unmap_all_super_partitions();
        if unmapped > 0 {
            emit(format!(
                "[OTA] 已释放 {unmapped} 个 super 动态分区映射（剩余占用 {remaining}）"
            ));
        }
        engine(&bin, path, offset, &props, emit)?;
        emit(format!("[OTA] 请核对下次启动槽位为 {slot}"));
    } else {
        emit(
            "[OTA] 缺少 update_engine_sideload，使用内置写入，校验 SHA-256，不验证发布者签名"
                .into(),
        );
        let expected = props
            .lines()
            .find_map(|s| s.strip_prefix("FILE_HASH="))
            .context("缺少 FILE_HASH")?;
        src.seek(SeekFrom::Start(offset))?;
        ensure!(
            base64::engine::general_purpose::STANDARD.encode(digest(&mut src, size)?) == expected,
            "payload SHA-256 不匹配"
        );
        let data_len = m.signatures_offset.unwrap_or(size - start);
        ensure!(data_len <= size - start, "签名偏移越界");
        super::ab::prepare_inactive_slot_for_ota(running, slot)
            .context("写入前保护 /misc BCB 槽位失败")?;
        fallback(&mut src, &m, offset + start, data_len, slot, emit)
            .map_err(|e| anyhow::anyhow!("{e:#}，请勿切槽"))?;
    }
    emit("[进度] 100%".into());
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use io::Cursor;

    #[test]
    fn crau_big_endian_and_bounds() {
        let mut h = [0; 24];
        h[..4].copy_from_slice(b"CrAU");
        h[11] = 2;
        h[18] = 1;
        h[23] = 5;
        assert_eq!(header(&h, 285).unwrap(), (256, 285));
        assert!(header(&h, 284).is_err());
        h[12] = 1;
        assert!(header(&h, u64::MAX).is_err());
        h[12] = 0;
        h[11] = 1;
        assert!(header(&h, 285).is_err());
        h[11] = 2;
        h[0] = 0;
        assert!(header(&h, 285).is_err());
    }

    #[test]
    fn manifest_wire_fields_and_delta_rejection() {
        // DeltaArchiveManifest.partitions[0]: boot, ZERO, dst_extents [(0,1)].
        let wire = [
            106, 16, 10, 4, 98, 111, 111, 116, 66, 8, 8, 6, 50, 4, 8, 0, 16, 1,
        ];
        let m = manifest(&wire).unwrap();
        assert_eq!(m.block_size(), 4096);
        assert_eq!(m.partitions[0].name, "boot");
        let op = &m.partitions[0].ops[0];
        assert_eq!(op.kind, Some(6));
        assert_eq!(op.dst[0].blocks, 1);
        assert!(manifest(&wire[..16]).is_err());
        for field in [vec![96, 1], vec![128, 1, 1]] {
            assert!(manifest(&[wire.as_slice(), &field].concat())
                .unwrap_err()
                .to_string()
                .contains("不支持"));
        }
        let mut m = m;
        m.partitions[0].old = Some(vec![]);
        assert!(manifest(&m.encode_to_vec()).is_err());
        m.partitions[0].old = None;
        m.partitions[0].name = "../boot".into();
        assert!(manifest(&m.encode_to_vec()).is_err());
    }

    #[test]
    fn four_full_operations_scatter_and_bounds() {
        let plain = [vec![65; 512], vec![66; 512]].concat();
        let bz = vec![
            66, 90, 104, 57, 49, 65, 89, 38, 83, 89, 88, 86, 27, 213, 0, 0, 0, 4, 0, 176, 0, 0, 8,
            32, 0, 48, 204, 9, 50, 52, 46, 40, 163, 34, 113, 119, 36, 83, 133, 9, 5, 133, 97, 189,
            80,
        ];
        let xz = vec![
            253, 55, 122, 88, 90, 0, 0, 4, 230, 214, 180, 70, 2, 0, 33, 1, 22, 0, 0, 0, 116, 47,
            229, 163, 224, 3, 255, 0, 13, 93, 0, 32, 239, 251, 190, 179, 128, 197, 188, 144, 173,
            151, 34, 0, 0, 0, 0, 0, 38, 187, 227, 107, 89, 47, 238, 221, 0, 1, 41, 128, 8, 0, 0, 0,
            94, 24, 164, 151, 177, 196, 103, 251, 2, 0, 0, 0, 0, 4, 89, 90,
        ];
        for (kind, data) in [(0, plain), (1, bz), (8, xz), (6, vec![])] {
            let op = Op {
                kind: Some(kind),
                length: data.len() as u64,
                dst: vec![
                    Extent {
                        start: Some(1),
                        blocks: 1,
                    },
                    Extent {
                        start: Some(0),
                        blocks: 1,
                    },
                ],
                ..Op::default()
            };
            let mut p = Partition {
                ops: vec![op.clone()],
                new: Some(Info {
                    size: 1024,
                    hash: vec![0; 32],
                }),
                ..Partition::default()
            };
            check_plan(&p, 512, 1024).unwrap();
            let mut dst = Cursor::new(vec![99; 1024]);
            apply_op(&mut Cursor::new(data), 0, 512, &op, &mut dst).unwrap();
            let expected = if kind == 6 {
                vec![0; 1024]
            } else {
                [vec![66; 512], vec![65; 512]].concat()
            };
            assert_eq!(dst.into_inner(), expected);
            p.ops[0].dst[0].start = Some(0);
            assert!(check_plan(&p, 512, 1024).is_err());
            p.ops[0].dst[0].start = Some(u64::MAX);
            assert!(check_plan(&p, 512, 1024).is_err());
        }
    }

    #[test]
    fn engine_segment_progress() {
        let mut p = Progress::default();
        assert_eq!(p.parse("progress 0.5 0"), Some(0));
        assert_eq!(p.parse("set_progress 0.4"), Some(20));
        assert_eq!(p.parse("progress 0.5 0"), Some(50));
        assert_eq!(p.parse("set_progress 0.4"), Some(70));
        assert_eq!(p.parse("set_progress NaN"), None);
    }

    #[test]
    fn progress_is_monotonic_across_partitions() {
        let mut p = Progress::default();
        assert_eq!(p.parse("progress 0.600000 0"), Some(0));
        assert_eq!(p.parse("set_progress 0.500000"), Some(30));
        assert_eq!(p.parse("progress 0.200000 0"), Some(60));
        assert_eq!(p.parse("set_progress 0.500000"), Some(70));
        // Even if updater emits a lower fraction later, displayed progress must not regress.
        assert_eq!(p.parse("set_progress 0.100000"), Some(70));
        assert_eq!(p.parse("progress 0.200000 0"), Some(80));
        assert_eq!(p.parse("set_progress 1.000000"), Some(99));
    }

    #[test]
    fn parse_meridian_ota_json_and_ors_triggers() {
        let valid = r#"{"zip_path": "/sdcard/Download/YuccaOTA_dm3q_v1_to_v2.zip", "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", "wipe_cache": true, "extra": [1, {"a": "b"}]}"#;
        let (zp, sha, wipe) = parse_meridian_ota_json(valid).unwrap();
        assert_eq!(zp, PathBuf::from("/sdcard/Download/YuccaOTA_dm3q_v1_to_v2.zip"));
        assert_eq!(sha.as_deref(), Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"));
        assert!(wipe);

        assert!(parse_meridian_ota_json(r#"{"zip_path": "relative.zip", "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}"#).is_err());
        assert!(parse_meridian_ota_json(r#"{"zip_path": "/sdcard/a.zip"}"#).is_err());
        assert!(parse_meridian_ota_json(r#"{"zip_path": "/sdcard/a.zip", "sha256": "short"}"#).is_err());

        let ors = "# comment\ninstall \"/data/media/0/ota.zip\"\nwipe cache\ncmd reboot\n";
        let (zp2, _, wipe2) = parse_openrecoveryscript(ors).unwrap().unwrap();
        assert_eq!(zp2, PathBuf::from("/data/media/0/ota.zip"));
        assert!(wipe2);
        assert!(parse_openrecoveryscript("wipe data\ninstall /sdcard/a.zip\n").is_err());
    }

    #[test]
    fn claim_unattended_trigger_is_one_shot() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-ota-claim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let trigger = dir.join("meridian_ota.json");
        std::fs::write(
            &trigger,
            r#"{"zip_path": "/data/media/0/update.zip", "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "wipe_cache": false}"#,
        )?;
        let job = claim_unattended_trigger_in(&[dir.as_path()]).unwrap()?;
        assert_eq!(job.zip_path, PathBuf::from("/data/media/0/update.zip"));
        assert!(!trigger.exists(), "original trigger must be removed/renamed immediately");
        assert!(job.claimed_trigger.exists());
        assert!(claim_unattended_trigger_in(&[dir.as_path()]).is_none());

        // Malformed trigger must also be consumed once to prevent bootloop.
        std::fs::write(&trigger, b"{broken json")?;
        assert!(claim_unattended_trigger_in(&[dir.as_path()]).unwrap().is_err());
        assert!(!trigger.exists());

        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn builtin_ota_cert_parses_as_rsa_public_key() {
        let der = parse_pem_cert_der(BUILTIN_OTA_CERT_PEM).unwrap();
        let (spki, n, e) = extract_spki_and_rsa(&der).unwrap();
        assert!(!spki.is_empty());
        assert!(n.len() >= 256); // 2048-bit RSA
        assert_eq!(e, &[0x01, 0x00, 0x01]);
    }

    #[test]
    fn verify_ota_package_accepts_python_signed_zip_and_rejects_tamper() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-ota-sig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let key = dir.join("test.pem");
        let cert = dir.join("test.x509.pem");
        let other_key = dir.join("other.pem");
        let other_cert = dir.join("other.x509.pem");
        let zip_path = dir.join("signed.zip");
        for (k, c, subj) in [
            (&key, &cert, "/CN=Yucca Test"),
            (&other_key, &other_cert, "/CN=Untrusted"),
        ] {
            let st = Command::new("openssl")
                .args([
                    "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                    "-keyout", &k.to_string_lossy(),
                    "-out", &c.to_string_lossy(),
                    "-days", "1", "-subj", subj,
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            assert!(st.success());
        }
        let signer_py = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ota-core-worktree/builder/ota_signing.py");
        if !signer_py.is_file() {
            let _ = std::fs::remove_dir_all(&dir);
            return Ok(());
        }
        let script = format!(
            "import sys, zipfile; from pathlib import Path; sys.path.insert(0, r'{}'); import ota_signing; \
             z = Path(r'{}'); \
             zf = zipfile.ZipFile(z, 'w'); zf.writestr('hello.txt', b'yucca-ota-test'); zf.close(); \
             ota_signing.sign_zip(z, Path(r'{}'), Path(r'{}'))",
            signer_py.parent().unwrap().display(),
            zip_path.display(),
            key.display(),
            cert.display(),
        );
        let st = Command::new("python3").args(["-c", &script]).status()?;
        assert!(st.success());

        let cert_pem = std::fs::read_to_string(&cert)?;
        let other_pem = std::fs::read_to_string(&other_cert)?;
        let actual_sha = verify_ota_package(&zip_path, None, &cert_pem, &mut |_| {})?;
        // Exact SHA-256 passes
        verify_ota_package(&zip_path, Some(&actual_sha), &cert_pem, &mut |_| {})?;
        // Wrong SHA-256 fails
        assert!(verify_ota_package(&zip_path, Some(&"0".repeat(64)), &cert_pem, &mut |_| {}).is_err());
        // Untrusted certificate fails
        assert!(verify_ota_package(&zip_path, Some(&actual_sha), &other_pem, &mut |_| {}).is_err());
        // 1-byte tamper in ZIP body fails
        let mut raw = std::fs::read(&zip_path)?;
        raw[0] ^= 0x01;
        std::fs::write(&zip_path, &raw)?;
        assert!(verify_ota_package(&zip_path, None, &cert_pem, &mut |_| {}).is_err());

        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
