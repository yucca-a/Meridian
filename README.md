# Meridian Recovery

A native Rust Android Recovery crafted for **YuccaOS**, featuring a One UI 9 design language (with swappable OxygenOS theme support) and zero external C/C++ graphics dependencies.

## Architecture

- `crates/meridian-core`: Device metadata, partition/storage models, platform backend trait, and time-of-day flashing advice.
- `crates/meridian-ui`: Pure-Rust 2D vector renderer (`tiny-skia` + `ab_glyph`) implementing One UI 9 Dark/Light & OxygenOS themes.
- `crates/meridian-preview`: Desktop PNG preview generator at target device resolution.
- `crates/meridian-recovery`: Static `aarch64-unknown-linux-musl` native recovery binary using Linux DRM/KMS dumb-buffers (with `fbdev` fallback) and `evdev` multi-touch calibration.

## License

Licensed under the **GNU Affero General Public License v3.0 (AGPL-3.0-only)**. See [LICENSE](LICENSE).
