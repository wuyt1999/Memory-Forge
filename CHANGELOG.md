# 更新日志 / Changelog

本页记录 Yutian 维护的非官方增强版。增强版独立编号，源自 VoidCraft 的 [Memory Forge v4.0.0-beta.1](https://github.com/voidcraft-dev/memory-forge-rs/tree/7b1f1d604e8c949fa6d8269e5eae6c1ff71059ce)。目前没有公开发行包。

## v1.0.0 · 首个正式版本（待发布） / First stable version (unreleased)

- 在 Windows x64 上按项目管理本机及多台 Linux 服务器的 Codex 对话，支持 SSH 按需读取、跨页搜索和只读浏览压缩记录。
- 选中普通消息即可编辑。写入前备份，提供修改记录或整份远程会话恢复。修改历史记录不保证更新运行中的模型上下文。
- 使用独立的增强版版本号。应用名称、图标、应用标识和数据目录保持不变，升级前请备份数据并退出旧版。
- The first stable version brings local and SSH Codex browsing, search, guarded edits and recovery to Windows x64. Existing enhanced-edition settings remain in place.

## 0.1.0-beta.2 · 内部测试 / Internal testing

- Windows x64 候选包加入第三方声明及其 SHA-256 校验。构建时重映射本机路径，打包前检查主程序和内嵌 SSH 工作进程。
- Windows packages now include third-party notices and check for private build paths in both executables.

- 在「关于」页区分增强版、维护者与原项目，保留原名称、图标和署名。
- 补充[中文](README.md)及[英文](README_EN.md)首页、合成数据截图、使用教程、[安全说明](SECURITY.md)和[贡献指南](CONTRIBUTING.md)。
- 整理 Windows x64 候选依赖的[第三方许可材料](docs/DEPENDENCIES.md)。旧版 0.1.0-beta.1 ZIP 未包含这批材料。

## 0.1.0-beta.1 · 内部测试候选 / Internal candidate

- 个人版聚焦 Codex。可选择本机只读访问、授权修改或仅使用 SSH。
- 按项目和标题查找会话，支持折叠 GPT 回复、显示用户消息时间及只读搜索 Zstd 压缩记录。
- 管理多个 Linux SSH 目标，核对主机指纹，按需读取正文，支持跨页搜索和缓存策略选择。
- 编辑普通消息时校验版本，按条件同步关联副本。支持写入前备份、恢复与部分占用场景下的临时归档和取消归档。
- 已知限制见[使用教程](docs/USER_GUIDE.md#faq)。修改历史记录不保证更新运行中的上下文或独立记忆。

Windows x64 only. This internal candidate focuses on local and SSH Codex history, on-demand browsing, read-only Zstd support and guarded edits with backups. No public binary is available yet. See the [English guide](docs/USER_GUIDE_EN.md).
