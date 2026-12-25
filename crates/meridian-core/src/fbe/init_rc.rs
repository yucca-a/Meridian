//! Clean-room Android `init.*.rc` service definition & VINTF manifest XML parser.
//!
//! Enables Skyward-style exact HAL discovery across Xiaomi HyperOS, Samsung One UI,
//! OnePlus, and Pixel (Android 14–17) without fragile filename-only guessing:
//! - Parses `service <name> <binary> [args...]`, `interface aidl|hidl <fqname>`,
//!   `setenv <K> <V>`, `class <c>`, `user <u>`, `group <g...>` from `*.rc`.
//! - Parses `<hal format="aidl|hidl">` entries from VINTF manifest XML fragments.

/// Parsed `service` block from an Android `init.*.rc` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitRcService {
    pub name: String,
    pub binary: String,
    pub args: Vec<String>,
    pub interfaces: Vec<(String, String)>, // (kind: "aidl"|"hidl", fqname)
    pub env: Vec<(String, String)>,
    pub classes: Vec<String>,
    pub user: Option<String>,
    pub groups: Vec<String>,
    pub disabled: bool,
    pub oneshot: bool,
}

impl InitRcService {
    /// Returns true if this service declares an AIDL or HIDL interface containing `needle`.
    pub fn provides_interface(&self, needle: &str) -> bool {
        let low = needle.to_ascii_lowercase();
        self.interfaces
            .iter()
            .any(|(_, fq)| fq.to_ascii_lowercase().contains(&low))
    }

    pub fn is_keymint(&self) -> bool {
        self.provides_interface("keymint.ikeymintdevice")
            || self.provides_interface("keymaster")
            || self.binary.to_ascii_lowercase().contains("keymint")
    }

    pub fn is_strongbox(&self) -> bool {
        self.interfaces
            .iter()
            .any(|(_, fq)| fq.to_ascii_lowercase().contains("strongbox"))
            || self.name.to_ascii_lowercase().contains("strongbox")
            || self.binary.to_ascii_lowercase().contains("strongbox")
    }

    pub fn is_weaver(&self) -> bool {
        self.provides_interface("weaver.iweaver")
            || self.binary.to_ascii_lowercase().contains("weaver")
    }

    pub fn is_gatekeeper(&self) -> bool {
        self.provides_interface("gatekeeper.igatekeeper")
            || self.provides_interface("android.hardware.gatekeeper")
            || self.binary.to_ascii_lowercase().contains("gatekeeper")
    }

    pub fn is_tee_or_ese_dep(&self) -> bool {
        let n = self.name.to_ascii_lowercase();
        let b = self.binary.to_ascii_lowercase();
        const PATTERNS: &[&str] = &[
            "qseecomd",
            "ssgtzd",
            "qteeconnector",
            "keymaster_attestation",
            "tzdaemon",
            "teegris",
            "vaultkeeper",
            "esecomm",
            "secure_element",
            "se_service",
            "st21nfc",
            "nxp_ese",
            "thales",
            "mcdrivers",
            "tee-supplicant",
            "mink",
            "qwesd",
        ];
        PATTERNS.iter().any(|p| n.contains(p) || b.contains(p))
            || self.provides_interface("secure_element")
            || self.provides_interface("qseecom")
            || self.provides_interface("qteeconnector")
    }
}

/// Split an Android `init.rc` line respecting double quotes.
fn split_rc_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => break,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            '\\' if in_quotes => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Parse all `service` definitions from an Android `init.*.rc` file.
pub fn parse_init_rc(text: &str) -> Vec<InitRcService> {
    let mut services = Vec::new();
    let mut current: Option<InitRcService> = None;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let is_indented = raw_line.starts_with(' ') || raw_line.starts_with('\t');
        let toks = split_rc_tokens(trimmed);
        if toks.is_empty() {
            continue;
        }

        if !is_indented {
            if let Some(svc) = current.take() {
                services.push(svc);
            }
            if toks[0] == "service" && toks.len() >= 3 {
                current = Some(InitRcService {
                    name: toks[1].clone(),
                    binary: toks[2].clone(),
                    args: toks[3..].to_vec(),
                    interfaces: Vec::new(),
                    env: Vec::new(),
                    classes: Vec::new(),
                    user: None,
                    groups: Vec::new(),
                    disabled: false,
                    oneshot: false,
                });
            }
            continue;
        }

        if let Some(ref mut svc) = current {
            match toks[0].as_str() {
                "interface" if toks.len() >= 3 => {
                    svc.interfaces.push((toks[1].clone(), toks[2].clone()));
                }
                "setenv" if toks.len() >= 3 => {
                    svc.env.push((toks[1].clone(), toks[2].clone()));
                }
                "class" if toks.len() >= 2 => {
                    svc.classes.extend(toks[1..].iter().cloned());
                }
                "user" if toks.len() >= 2 => {
                    svc.user = Some(toks[1].clone());
                }
                "group" if toks.len() >= 2 => {
                    svc.groups.extend(toks[1..].iter().cloned());
                }
                "disabled" => svc.disabled = true,
                "oneshot" => svc.oneshot = true,
                _ => {}
            }
        }
    }

    if let Some(svc) = current.take() {
        services.push(svc);
    }
    services
}

/// Summary of a HAL declared in Android VINTF `manifest*.xml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VintfHalEntry {
    pub format: String, // "aidl" | "hidl"
    pub name: String,
    pub version: Option<String>,
    pub fqnames: Vec<String>,
}

/// Lightweight clean-room XML tag extractor for Android VINTF `<hal>...</hal>` blocks.
pub fn parse_vintf_manifest(xml: &str) -> Vec<VintfHalEntry> {
    let mut out = Vec::new();
    let mut cursor = xml;
    while let Some(start) = cursor.find("<hal") {
        let rest = &cursor[start..];
        let Some(tag_end) = rest.find('>') else {
            break;
        };
        let open_tag = &rest[..tag_end];
        let format = extract_xml_attr(open_tag, "format").unwrap_or_else(|| "hidl".to_string());
        let after_open = &rest[tag_end + 1..];
        let Some(close) = after_open.find("</hal>") else {
            break;
        };
        let body = &after_open[..close];
        if let Some(name) = extract_xml_tag_text(body, "name") {
            let version = extract_xml_tag_text(body, "version");
            let mut fqnames = extract_all_xml_tag_texts(body, "fqname");
            // Older/newer manifests may split <interface><name>...</name><instance>...</instance></interface>
            if fqnames.is_empty() {
                let mut icur = body;
                while let Some(ist) = icur.find("<interface>") {
                    let irest = &icur[ist + 11..];
                    let Some(iend) = irest.find("</interface>") else {
                        break;
                    };
                    let ibody = &irest[..iend];
                    if let Some(iname) = extract_xml_tag_text(ibody, "name") {
                        let insts = extract_all_xml_tag_texts(ibody, "instance");
                        for inst in insts {
                            fqnames.push(format!("{iname}/{inst}"));
                        }
                    }
                    icur = &irest[iend + 12..];
                }
            }
            out.push(VintfHalEntry {
                format,
                name,
                version,
                fqnames,
            });
        }
        cursor = &after_open[close + 6..];
    }
    out
}

fn extract_xml_attr(open_tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let pos = open_tag.find(&needle)?;
    let rest = &open_tag[pos + needle.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].trim().to_string())
}

fn extract_xml_tag_text(body: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = body.find(&open)? + open.len();
    let end = body[start..].find(&close)?;
    let v = body[start..start + end].trim();
    if v.is_empty() { None } else { Some(v.to_string()) }
}

fn extract_all_xml_tag_texts(body: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut cur = body;
    while let Some(s) = cur.find(&open) {
        let after = &cur[s + open.len()..];
        let Some(e) = after.find(&close) else {
            break;
        };
        let v = after[..e].trim();
        if !v.is_empty() {
            out.push(v.to_string());
        }
        cur = &after[e + close.len()..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_qcom_and_samsung_init_rc_services() {
        let rc = r#"
# Qualcomm KeyMint + Weaver RC
on early-init
    mkdir /mnt/vendor/persist/data 0700 system system

service vendor.keymint-qti /vendor/bin/hw/android.hardware.security.keymint-service-qti --mode tee
    interface aidl android.hardware.security.keymint.IKeyMintDevice/default
    interface aidl android.hardware.security.sharedsecret.ISharedSecret/default
    setenv QSEECOM_TIMEOUT 5000
    class early_hal
    user nobody
    group drmrpc

service vendor.weaver-nxp /vendor/bin/hw/android.hardware.weaver-service.nxp
    interface aidl android.hardware.weaver.IWeaver/default
    class hal
    user secure_element
"#;
        let svcs = parse_init_rc(rc);
        assert_eq!(svcs.len(), 2);
        assert_eq!(svcs[0].name, "vendor.keymint-qti");
        assert_eq!(svcs[0].args, vec!["--mode", "tee"]);
        assert_eq!(svcs[0].env, vec![("QSEECOM_TIMEOUT".into(), "5000".into())]);
        assert!(svcs[0].is_keymint());
        assert!(!svcs[0].is_strongbox());

        assert_eq!(svcs[1].name, "vendor.weaver-nxp");
        assert!(svcs[1].is_weaver());
    }

    #[test]
    fn parse_vintf_manifest_aidl_and_strongbox() {
        let xml = r#"
<manifest version="7.0" type="device">
    <hal format="aidl">
        <name>android.hardware.security.keymint</name>
        <version>3</version>
        <fqname>IKeyMintDevice/default</fqname>
        <fqname>IKeyMintDevice/strongbox</fqname>
    </hal>
    <hal format="aidl">
        <name>android.hardware.weaver</name>
        <version>2</version>
        <interface>
            <name>IWeaver</name>
            <instance>default</instance>
        </interface>
    </hal>
</manifest>
"#;
        let hals = parse_vintf_manifest(xml);
        assert_eq!(hals.len(), 2);
        assert_eq!(hals[0].format, "aidl");
        assert_eq!(hals[0].version.as_deref(), Some("3"));
        assert_eq!(
            hals[0].fqnames,
            vec!["IKeyMintDevice/default", "IKeyMintDevice/strongbox"]
        );
        assert_eq!(hals[1].fqnames, vec!["IWeaver/default"]);
    }
}
