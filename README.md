<div align="center">

<img src="public/memory-forge.svg" alt="Memory Forge" width="92" />

# Memory Forge

**非官方增强版 · 在 Windows 上管理本机和 Linux 服务器的 Codex 对话**

![Release v1.1.0](docs/badges/version.svg) ![Windows x64](docs/badges/platform.svg) [![License MIT](docs/badges/license.svg)](LICENSE)

[GitHub](https://github.com/wuyt1999/Memory-Forge) · [Gitee](https://gitee.com/wuyt1999/Memory-Forge) · [English](README_EN.md) · [使用教程](docs/USER_GUIDE.md) · [更新日志](CHANGELOG.md) · [数据安全](SECURITY.md) · [参与贡献](CONTRIBUTING.md)

</div>

在办公室的服务器上讨论过一个方案，回到本机后只记得项目名？从左上角选中服务器，打开项目，搜索标题或消息正文。想修正一条记录时，可以直接在对话中编辑，再从备份恢复。

## 下载 Windows x64 免安装版

| 下载源 | 程序包 | 完整性校验（可选） | 版本记录 |
|---|---|---|---|
| Gitee | **[下载 v1.1.0 ZIP](https://gitee.com/wuyt1999/Memory-Forge/releases/download/v1.1.0/Memory-Forge-v1.1.0-windows-x64.zip)** | [SHA-256](https://gitee.com/wuyt1999/Memory-Forge/releases/download/v1.1.0/Memory-Forge-v1.1.0-windows-x64.zip.sha256) | [全部版本](https://gitee.com/wuyt1999/Memory-Forge/releases) |
| GitHub | **[下载 v1.1.0 ZIP](https://github.com/wuyt1999/Memory-Forge/releases/download/v1.1.0/Memory-Forge-v1.1.0-windows-x64.zip)** | [SHA-256](https://github.com/wuyt1999/Memory-Forge/releases/download/v1.1.0/Memory-Forge-v1.1.0-windows-x64.zip.sha256) | [全部版本](https://github.com/wuyt1999/Memory-Forge/releases) |

两站提供相同的文件。国内用户可优先选择 Gitee。下载 ZIP 后解压到新目录，运行 `Memory Forge.exe`。升级前请先退出旧版并[备份数据](docs/USER_GUIDE.md#upgrade)。发行页自动生成的源码包不含可执行程序。

本版本由 **Yutian** 独立维护，基于 **VoidCraft** 的 [Memory Forge v4.0.0](https://github.com/voidcraft-dev/memory-forge-rs/tree/27af650586f317a2041db64fc261ed268dce8936)。沿用原项目名称和图标。

![按项目浏览远程 Codex 会话，展开其中一条回复](docs/images/sessions.png)

*截图来自本项目实际界面，主机、目录、消息与备份均由合成数据提供。*

## 可以做什么

| 场景 | 本机 Codex | SSH 远程 Codex |
|---|---|---|
| 找对话 | 识别标题、项目目录，支持搜索 | 先读取标题和项目线索，按需打开正文，可跨页搜索 |
| 读长对话 | 显示用户消息时间，可折叠 GPT 回复 | 默认从最新消息开始，可加载较早的消息 |
| 编辑普通和压缩记录 | 读取、搜索和修改 `.jsonl` 与 `.jsonl.zst` | 修改压缩记录还需服务器提供 `libzstd.so.1` |
| 清理对话 | 批量擦除、整轮删除、修改记录与批次撤销 | 校验版本和占用，写入前备份，可恢复整份记录 |

原版支持多个 AI 平台。这个增强版只开放 Codex，保留上游其他平台的源码。已归档的本机 Codex 记录只读。长对话删轮时优先复用有效摘要。若需调用模型重建摘要，会先单独询问，可能产生费用。修改文件不会自动改写正在运行的模型上下文、已有回复或独立的长期记忆。

## 从哪里开始

1. **只用本机**　首次使用会自动启用有效的默认 Codex 目录并允许编辑。只想浏览时，在设置中勾选「只读模式」并保存。
2. **只用远程**　选择「仅使用 SSH」，从「管理远程服务器」添加服务器或导入本机 SSH 配置。核对主机和用户公钥指纹后连接。
3. **第一次编辑**　先用无敏感内容的测试会话。确认左上角的数据源，双击可编辑消息，核对原文后保存。若写入结果不明，先核对文件与备份，避免重复提交。

![SSH 服务器管理，两个已验证目标与一个待验证目标](docs/images/servers.png)

SSH 浏览使用已有的 OpenSSH 和 SFTP，无需远程图形界面、额外监听端口或新常驻服务。远程写入还需要 Python 3 和兼容的 Linux 文件保护机制。临时归档有额外条件。

**操作指引**　[首次启动和 SSH 配置](docs/USER_GUIDE.md#connect) · [找回无标题会话](docs/USER_GUIDE.md#browse) · [编辑、占用和恢复](docs/USER_GUIDE.md#edit) · [常见问题](docs/USER_GUIDE.md#faq)

## 开发和许可

- 从源码体验请按[开发指南](CONTRIBUTING.md#setup)启动合成样例。开发构建与个人版具有不同的应用标识及配置目录。
- 提交问题前请先阅读[安全说明](SECURITY.md)。请勿上传真实聊天、数据库、私钥或公司服务器配置。
- 感谢 [VoidCraft](https://github.com/voidcraft-dev) 和原项目贡献者。保留原始 [MIT 许可](LICENSE)。第三方组件适用各自条款，见[许可说明](docs/DEPENDENCIES.md)和[完整声明](THIRD_PARTY_NOTICES.txt)。
