# Meridian Recovery

面向 **Meridian OS** 的原生 Rust Android Recovery（AGPL-3.0-only，零 C/C++ 图形库依赖），采用贴合真机规范的 One UI 9 视觉语言。

## 核心特性

- **原生显示与交互**：Linux DRM/KMS Dual-LM Atomic 管线（`fbdev` 兜底），120Hz 跟手下拉快捷面板、双侧贝塞尔边缘返回、息屏彻底释放 KMS 管线并支持电源键/双击唤醒。
- **功耗与触感**：高通 LPM 深度睡眠与三星 USB 充电限流解除、OLED Gamma 2.4 感知背光曲线、线性马达 EV_FF 触觉反馈（支持 Cirrus CS40L26 原厂 RAM 波形）。
- **完整 Recovery 工具集**：ZIP/IMG 流式实时日志刷入、ADB Sideload、TWRP 级多分区（含 `super`、`boot`、`init_boot`、`efs` 等）备份与恢复、Magisk/KernelSU 模块管理、终端与文件管理。

## 仓库结构

- `crates/meridian-core`：设备信息、分区/存储模型、平台抽象 Trait。
- `crates/meridian-ui`：纯 Rust 2D 矢量渲染引擎（`tiny-skia` + `ab_glyph`）与 One UI 9 组件体系。
- `crates/meridian-recovery`：静态 `aarch64-unknown-linux-musl` 真机 Recovery 二进制。
- `crates/meridian-preview`：桌面端多分辨率 UI 预览图生成工具。
- `scripts/`：Recovery 打包脚本（支持 `magiskboot` 注入二进制、固件与 USB 配置修补）。

## License

Licensed under the **GNU Affero General Public License v3.0 (AGPL-3.0-only)**. See [LICENSE](LICENSE).
