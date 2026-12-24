# Memory Forge 增强版云端发布

[工作流](../.github/workflows/windows.yml) · [运行记录](https://github.com/wuyt1999/Memory-Forge/actions/workflows/windows.yml)

向 main 推送或提交合并请求时，如果改动仅涉及 README、.gitignore、更新日志、贡献指南、安全说明、AGENTS.md 或工作流列出的普通文档和截图，GitHub 会跳过 Windows CI。混有代码、依赖、工作流或随包分发的文件时照常构建。手动运行和版本标签不受影响。

跳过构建的提交没有自己的工件。如果直接在该提交上打正式标签，发布流程会完整构建，不会复用其他提交的产物。

未被过滤的 main 推送、合并请求以及手动留空 mirror_tag 时，工作流会运行 Windows 合成会话回归与桌面打包。Linux 下载 windows-x64 工件，复核压缩包内文件、许可证、校验值并预览发布说明。工件保留 14 天。普通提交不会发布版本。

## 正式发布

仓库的 Actions Secrets 需要配置有本仓库发布权限的 GITEE_TOKEN，仅同步步骤使用。GitHub 使用本次运行的内置令牌。发布前审查工作流和标签目标，限制标签写入权限。

v1.0.0 是已发布版本，禁止重新发布或补传。下例使用未来版本 1.0.1。先更新增强版配置 src-tauri/tauri.personal.conf.json、相关打包脚本、测试和文档中的版本引用，补齐 CHANGELOG.md 对应章节。保留上游基础版本号。

发布电脑只需要 Git、两个平台的 SSH 写权限、PowerShell 和 Python 3.11+。从公开 GitHub 仓库使用 SSH 克隆，保留 origin 或 github 指向该仓库，另加 gitee 指向对应的 Gitee SSH 地址。脚本会拒绝禁用推送或地址不符的远端。换电脑无需复制 Gitee 令牌。

先将同一提交同步到双方 main，等待 CI 通过，在干净的 main 上执行预检。第二条命令仅在确认正式发布后执行。

```powershell
.\tools\publish.ps1 -Version 1.0.1 -DryRun
.\tools\publish.ps1 -Version 1.0.1
```

预检不创建标签。正式执行先推送 Gitee，再推送 GitHub 触发构建。如果仅 Gitee 成功，保留本地附注标签，在相同提交上重试。GitHub 已存在标签时脚本停止，请检查原 Actions 运行。

云端只接受与增强版版本对应、位于 main 历史且两端提交一致的稳定标签。测试与校验通过后创建 GitHub Release，下载同一份 ZIP 和 .zip.sha256 到同步任务，复核后上传至 Gitee 并下载比对。正式版未签名，请核对校验值。

## Rust 缓存与发布复用

Windows 构建与回归任务各自缓存 Cargo 依赖和编译结果。仅 main 推送写入缓存，常规 CI 仍会运行测试。首次构建、工具链或依赖变化及缓存被清理时，耗时可能增加。

main 的 CI 成功后，[复用演练](../.github/workflows/reuse.yml)自动下载刚验证的工件，校验版本、归档摘要、附件和发布说明。也可在 Actions 中选择 **Verify reusable Windows package → Run workflow**，分支选 main。演练只有读取权限，不创建标签或 Release。

正式标签仅复用本仓库同一提交的 main 推送产生的 windows-x64。原 CI 必须成功，构建、校验以及项目要求的回归任务均需通过。按运行 ID 和工件 ID 下载，发布前重新校验。标签、主线历史和双平台提交检查始终保留。

找不到符合条件的工件、已过 14 天保留期或查询超时时自动走完整构建。下载失败或摘要不符时停止发布，检查原 CI 和日志。需要重新生成时，在 Actions 中重新运行对应 main 推送的构建任务，待验证通过后重跑标签工作流。仅重跑发布任务会继续使用之前选定的工件。

## 附件并行与耗时

Gitee 同步默认最多并发处理 3 个文件。在 GitHub 仓库 Settings → Secrets and variables → Actions → Variables 中设置 GITEE_UPLOAD_WORKERS（整数 1～4）可调整上限，设为 1 即串行。无需改动令牌。先回读所有已存在的同名附件，全部校验通过才开始补传。每个文件独立重试和回读 SHA-256。出现错误时停止调度后续文件，等已开始的请求结束再决定能否恢复。若同一批既有临时错误又有校验冲突，优先停止并报告冲突。

打开 Windows CI and releases 的运行摘要查看 Pipeline。表中按本次尝试列出实际执行的任务和步骤（秒），包括 Rust 缓存、构建测试、验证、发布和同步。总耗时从首个任务开始到最后一个业务任务结束，含任务间等待，不含首次排队及生成报告。并行时间不累加。统计任务失败不阻断发布。

镜像任务另有 Gitee 明细，使用单调时钟记录各请求的开始偏移、尝试次数、耗时、结果和退避等待。Attachments including read-back 包含并行上传及回读校验，不能与各分项相加。Gitee 总时间不含下载 GitHub 源附件，那一步在 Pipeline 中单独列出。

在仓库根目录运行 `python -X utf8 -m tools.benchmark_gitee 目录路径`，目录应包含当前版本的完整发布附件。脚本仅连接本机回环 HTTP 服务，使用虚拟令牌，以每请求 100 ms、每连接上传 2 MiB/s 和下载 8 MiB/s 模拟传输。串行与最多三路并行各测三次，输出中位数。结果受附件大小分布和共享带宽影响，不代表公网速度。

## 失败恢复

Gitee 附件上传的网络超时为 300 秒，同步任务总时限为 60 分钟。遇到超时、断连、HTTP 408、429 或常见服务端临时错误，当前操作最多重试两次，分别等待 5 秒和 15 秒。服务端指定更长的 Retry-After 秒数时按其要求等待。

如果仍失败，脚本等待 60 秒，自动恢复一次。它重新核对双平台标签、发布记录与附件清单，下载校验已有文件，仅补传缺失文件。上传响应丢失时也会先查清单再决定是否重传。认证失败、标签不一致或校验冲突会停止同步。恢复只在当前任务内进行，任务被取消或达到总时限后需手动补同步。

- 编译或测试失败时不会运行发布任务。先查看失败步骤的日志，再修复原因。
- GitHub 发布成功、Gitee 失败时，检查令牌、标签和网络。修复后进入 Actions，选择 **Windows CI and releases → Run workflow**，分支选择 main，输入原标签作为 `mirror_tag`。不需要重打标签或重新编译。
- 若已有附件与 GitHub 校验值冲突，任务会停止。请先核实来源，避免强推、移动标签或覆盖已发布的文件。
- 两个平台不能原子发布，Gitee 创建 Release 后，上传完成前可能只有部分附件。以任务成功和校验结果为准。
