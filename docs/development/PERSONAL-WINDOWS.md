# Memory Forge v1.0.0 · Windows x64

这是由 Yutian 独立维护的 Memory Forge 非官方增强版。基于 [VoidCraft 的 Memory Forge 4.0.0-beta.1](https://github.com/voidcraft-dev/memory-forge-rs)，保留原项目 MIT 许可和署名。本包未签名。请核对下载来源与随包提供的 SHA-256 摘要。

## 开始使用

1. 将整个 ZIP 解压到新的文件夹，例如 `Memory Forge - Yutian`。请勿覆盖原版或从压缩包内直接启动。程序需要 Windows x64 和 Microsoft Edge WebView2 Runtime。SSH 使用 Windows OpenSSH 客户端。
2. 运行 `Memory Forge.exe`。沿用原版名称和图标。请通过所在目录、关于页版本号和文件属性中的公司名称区分版本。首次可选「仅使用 SSH」，也可确认本机 Codex 根目录，默认只读。切换目录后需重新选择编辑权限。
3. 在设置中添加服务器或导入本机 SSH 配置。首次连接须核对 known_hosts 中的主机指纹和用户公钥指纹。密钥文件需有配套 .pub，使用 Windows SSH Agent 时请预先加载 Ed25519 密钥。远程编辑需要服务器支持 Python 3 和相应的文件保护机制，临时归档还需兼容的 Codex 宿主及 websocket-client。

设置中可关闭「默认折叠 GPT 回复」或「隐藏无标题的远程会话」。编辑服务器时可在高级设置中选择纯内存缓存。要恢复远程备份，请打开会话右上角的「恢复备份」，核对时间和目标。恢复会替换整份记录。

## 数据与恢复

应用设置、本机索引和备份位于 `%APPDATA%\io.yutian.memoryforge`，WebView 数据在独立的本地应用目录。免安装包仍会在用户目录保存这些数据，移动 EXE 不会搬迁它们。启用本机编辑后写回所选目录中的原始记录，和 Codex、原版共享。初次测试请用副本，避免多个程序同时写入。压缩记录只读。

远程写入结果不明时先停止操作，核对服务器、会话、归档状态和备份。解除暂停只清除本地提示，不重发请求。自动归档时保持连接并等待最终回执。真实 Codex 宿主与完整桌面窗口的组合仍需验收。

## 更新、回退和移除

退出个人版后备份应用数据，保留原 ZIP。将新版本解压到另一个空目录。回退前先退出新版本，若数据库格式已变更，恢复与旧版本一致的应用数据副本后再启动旧程序。切换版本不会撤销已写入的聊天记录。移除程序只需删除解压出来的程序目录，保留用户数据和远端备份。

包内 SHA256SUMS 列出文件摘要。可在 PowerShell 中使用 `Get-FileHash -Algorithm SHA256 '.\Memory Forge.exe'` 对照检查。
