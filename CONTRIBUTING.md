# 参与贡献 / Contributing

这里维护 Memory Forge 的非官方增强版，重点是 Windows 上的本机和远程 Codex 会话。请先阅读[安全说明](SECURITY.md)。上游项目独立维护，向上游贡献时请单独提取通用改动，保留其他平台功能。

<a id="setup"></a>

## 在 Windows x64 上启动开发环境

准备 Git、PowerShell、Node.js 22.12+ 与 npm、Rust stable MSVC 工具链、Visual Studio C++ 生成工具和 Windows SDK。桌面运行需要 WebView2 Runtime，界面测试需要 Edge，脚本需要 Python 3。请在你信任的源码副本根目录操作。

```powershell
npm ci --ignore-scripts --no-audit --no-fund
npm run lab:init
npm run lab
```

- `lab:init` 只在首次建立隔离样例时运行。窗口标题应为 **Memory Forge Debug**，可在合成的本机、模拟服务器 A 和模拟服务器 B 之间切换。这里没有真实 SSH 连接。
- 首次准备依赖可能需要联网。离线验收要求 Rust 依赖已按对应 Cargo.lock 缓存。遇到缺包请先在允许联网的环境按锁文件准备，勿删除锁文件。
- 调试时请勿使用个人版、真实 Codex 根目录、个人 SSH 配置或生产服务器。不要直接启动 target 下的程序。样例打不开时请先检查隔离环境。

## 按改动范围验证

| 范围 | 命令 |
|---|---|
| 前端 | `npm run typecheck`，在仓库外执行构建输出，例如 `npx vite build --outDir "$env:TEMP\mf-build-$(New-Guid)"` |
| 界面交互 | `npm run test:e2e`，使用模拟后端 |
| Rust 主程序 | `npm run lab:test -- --offline` |
| SSH 传输与桌面集成 | `npm run lab:test:ssh` 和 `npm run ssh-lab:test` |
| 个人版入口与权限 | `npm run personal:check` |
| 纯文档 | 检查链接、截图、脱敏和示例命令 |

完整阶段验收使用 `npm run lab:stage`，需要额外准备 Linux 辅助程序的 `x86_64-unknown-linux-musl` 构建工具及依赖，会更新本机 Memory Forge Dev。普通贡献无需配置 WSL 或运行真实联网专项。内部打包命令 `npm run personal:package` 仅用于专门的候选验收，需要先退出个人版。仅分发已经完成发行验收的版本。

## 提交改动

1. 确认目标仓库的集成分支。若已开放 `dev`，从它创建 `codex/简短主题` 分支。使用自己的公开提交身份，先检查邮箱。
2. 每次聚焦一个问题。将 Codex 专属行为放在对应模块，通用修复与个人版界面策略分开。保留 `src/` 的 CRLF 和原作者署名。
3. 用合成样例复现问题并补充回归测试。涉及写入时覆盖版本冲突、备份、恢复及中断场景。新增依赖时更新锁文件和[许可清单](docs/DEPENDENCIES.md)。
4. 检查 `git diff --cached` 和 `git diff --cached --check`。不要提交构建产物、真实数据、私钥、日志或内部环境说明。
5. PR 描述写明动机、改动范围、复现步骤、已跑测试、未覆盖场景及回退办法。界面截图只用合成数据。安全问题请[私下报告](SECURITY.md)。

维护者请参阅[云端构建与发布流程](docs/releases.md)。

## English quick start

Use the Windows x64 prerequisites and PowerShell commands [above](#setup). Run `lab:init` once only. Verify the window says **Memory Forge Debug** and use synthetic data exclusively. Keep your change focused, include regression tests and list the checks you ran. Preserve upstream attribution and keep edition-specific choices separate from reusable fixes. Never include private history, credentials or binaries in a contribution.
