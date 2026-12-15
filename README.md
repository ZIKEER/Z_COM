# Z_COM

Z_COM 的 `dev_slint` 分支使用 Rust + Slint，支持串口、TCP/UDP 与调试探针 RTT。不依赖 WebView 或浏览器运行时，单个可执行文件即可运行。

默认使用 Slint 软件渲染。对照测试请使用 Release 版，将此分支与 `egui_dev` 的程序放在不同目录中。可以复制相同的 `config` 目录作为起点，不要共用 `logs` 和 `locks`。关闭其他实例后，用相同窗口尺寸、报文流、显示模式和图表规则分别测试。测试期间不要安装在线更新，以免切回正式版。

可选 GPU 对照：在单独的 PowerShell 窗口中设置 `$env:SLINT_BACKEND = 'winit-femtovg'`，再从该窗口启动 Slint 版；关闭该终端或执行 `Remove-Item Env:SLINT_BACKEND` 即可恢复默认。

## 主要能力

- 串口收发与运行时参数调整
- TCP/UDP Client、Server 通信
- SEGGER J-Link 与 probe-rs 双 RTT 后端
- HEX、ASCII、HEX+ASCII 与 ANSI 颜色显示
- 接收长行自动换行，旧报文写入临时磁盘缓存，可滚动查看完整历史
- 按规则提取数值并显示曲线与统计表格，支持导入日志及导入、导出 CSV
- 普通发送、自动发送和扩展发送（间隔支持 0 毫秒到约 49.7 天，可输入 1.5s、10m、2h 等时长）
- 按日期自动记录通信日志
- 单可执行文件发布，首次运行后在程序同级目录创建配置、日志和多实例数据
- Windows / Linux 绿色版运行，无需随程序分发许可证等外置文件
- GitHub / Gitee 双源检查、下载校验和单文件升级

## 快速开始

开发环境只需要 Rust stable 和对应平台的原生窗口/OpenGL 依赖，打包与版本管理也通过 `cargo xtask` 完成。

```powershell
cargo run --locked
```

检查与测试：

```powershell
cargo check --locked
cargo test --locked
```

统一修改版本号（同步 Cargo.toml 与 Cargo.lock）：

```powershell
cargo xtask version 0.3.1
```

三种构建方式：

```powershell
# 1. 原始构建，仅输出到 target/release/
cargo build --release --locked

# 2. Windows 日常开发包，输出到 dist/Z_COM_V版本号/Z_COM.exe
cargo xtask pack-win

# 3. 当前平台发布包，直接归集到 dist/release/v版本号/
cargo xtask pack-release
```

在 Windows x86_64 和 Linux x86_64 分别用同一份源码执行 `cargo xtask pack-release`，
将产物归集到同一 `dist` 目录。两个平台产物及源码指纹匹配后，脚本自动生成包含文件大小和 SHA-256 的
`release-manifest.json`，整个过程不需要手动复制文件。详细说明见
[开发、检查与打包](docs/development.md)。

## 文档

- [文档索引](docs/README.md)
- [使用与功能说明](docs/user-guide.md)
- [开发、检查与打包](docs/development.md)
- [Windows / Linux 跨平台说明](docs/cross-platform.md)
- [SEGGER / probe-rs 双 RTT 后端](docs/rtt-backends.md)
- [自定义 probe-rs MCU](docs/custom-probe-rs-targets.md)
- [功能状态与开发路线图](docs/roadmap.md)

当前版本以 `Cargo.toml` 中的版本号为准。正式功能状态、验收范围和
暂不支持项以[路线图](docs/roadmap.md)为准。

## 许可证

Z_COM 自有代码由 ZIKEER 以 [Apache License 2.0](LICENSE) 授权。
第三方组件继续适用各自的许可证，详情见 [NOTICE](NOTICE) 和
[第三方声明](THIRD_PARTY_NOTICES.md)。这些文档已内嵌到可执行文件，可在
“About → 开源许可”中离线查看；About 页面也提供
[GitHub](https://github.com/ZIKEER/Z_COM) 和
[Gitee](https://gitee.com/zzk11111111/Z_COM) 仓库入口。
