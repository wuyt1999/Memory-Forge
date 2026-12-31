# 安全与隐私

本说明适用于 Yutian 维护的 Memory Forge 非官方增强版 v1.1.0（Windows x64）。首次试用建议用合成会话或副本。[按步骤操作](docs/USER_GUIDE.md#edit) · [English guide](docs/USER_GUIDE_EN.md#edit)

## 哪些数据会留下来

| 位置 | 内容与注意事项 |
|---|---|
| 选定的 Codex 根目录 | 首次使用会自动启用有效的默认目录并允许编辑，已有设置优先。保存时写回原始记录，可能同步 Codex 数据库中的关联字段。其他使用同一目录的客户端也会看到改动。本机原生归档只读。压缩记录可以写回。 |
| Windows 的 `%APPDATA%\io.yutian.memoryforge` | 个人版保存应用设置、本机目录与读写偏好、索引和备份。关闭本机访问或移走程序不会清除既有副本。 |
| 本机远程配置与缓存 | 保存服务器地址、账号、密钥路径及信任信息。默认严格模式可持久化结构化元数据，不在会话缓存中保存消息正文或预览。标准模式可缓存预览。纯内存模式只改变会话缓存策略，已保存的主机配置仍会保留。 |
| WebView 本地存储 | 写入结果待核对时可记录服务器配置 ID、会话 ID、时间和释放状态等恢复线索，不含聊天正文。清理前先处理待核对事项。 |
| 远程 Linux | 写入时在记录所在目录下的 `.memory-forge-backups` 留下备份及配套同步信息。备份可能包含已清空的原文，须按原始对话的敏感级别保护。 |

请限制上述目录的访问权限，不要把它们放进公开仓库或共享网盘。卸载软件、切换缓存模式、清空消息和撤销主机信任都不能视为安全擦除。

## 摘要和模型调用

整轮删除会处理受影响的上下文摘要，尽量复用此前仍有效的摘要。仅在勾选本次允许使用 Token 并提交后，才会为重建摘要调用会话所在设备配置的 Codex 模型。该设备可能是远程服务器。保留的消息、工具结果和相关上下文可能发往所配置的服务商。请先确认有权发送这些内容。失败也可能计费。若不同意，请取消操作。

批量擦除保留事件结构。删轮不会撤销文件变动，也不能保证移除其他轮次的引用、独立记忆或备份中的原文。

## 连接和写入边界

- 只访问有授权的主机与目录。使用普通账号。从本机导入 SSH 配置会读取所选配置，验证连接时可能读取 `known_hosts`、公钥文件或通过 `ssh-add -L` 列出代理中的公钥。点击验证前先确认所选账号与目标。
- 通过管理员等独立渠道确认主机指纹。若指纹变化，先停止连接并确认原因，不要绕过检查。只连接可信服务器，远端管理员及同账号程序可能读取或更改记录。
- SSH 浏览可经 SFTP 完成。远程写入通过 SSH 按需运行 Python 3，可能更新文件和数据库。临时归档还依赖兼容的 Codex 宿主及 websocket-client。保护检查失败时请保留现场，不要强行解除占用或停止共享服务。
- 编辑前让目标会话空闲。恢复会替换整份记录，可能覆盖后续消息。遇到超时、断线或归档后会话消失，**不要重复保存**。先核查目标 ID、归档状态、实际正文和备份。解除本地暂停不会撤销或重发请求。[恢复步骤](docs/USER_GUIDE.md#faq)

## 私下报告漏洞 / Private reporting

若增强版仓库提供 **Security → Report a vulnerability**，请使用[私密报告入口](https://docs.github.com/en/code-security/how-tos/report-and-fix-vulnerabilities/report-privately)。若没有，请只公开询问维护者如何建立私密联系。当前尚未公布专用安全邮箱。

私下提供版本、影响范围、预期结果与合成数据复现步骤。请勿发送真实对话、备份、日志原件、数据库、令牌、私钥、账号、真实路径、IP、主机名或未脱敏截图。涉及本增强版的问题请先联系本版维护者。

Use the enhanced repository’s private vulnerability reporting option if available. Otherwise ask the maintainer for a private channel without disclosing the issue. Share a minimal synthetic reproduction privately. Never post credentials, chat logs, databases or server identifiers.
