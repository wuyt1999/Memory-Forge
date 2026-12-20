# 第三方组件与许可核对

[返回项目首页](../README.md) · [组件索引与许可全文](../THIRD_PARTY_NOTICES.txt) · [项目 MIT 许可](../LICENSE)

本页记录 Windows x64 增强版 v1.0.0 源码快照的核对方法。第三方声明适用于各自的组件。上游 Memory Forge 的版权声明和 MIT 许可保持原样。

## 如何查阅

打开 THIRD_PARTY_NOTICES.txt，搜索包名和版本，再查找编号所在的正文标题。例如，`option-ext 0.2.0` 对应 `===== L086 =====`。同一文本只收录一次，保留各包原有的许可表达式。条目下方给出该版本的来源。正文仅统一换行及行尾空白。

| 核对范围 | 条目 | 依据 |
|---|---:|---|
| 仅桌面程序 | 197 | Cargo，personal 功能 |
| 仅 SSH 工作进程 | 24 | Cargo，live-only 功能 |
| 两者共用 | 30 | 同名同版本计一次 |
| 界面 | 50 | Vite 输出中有代码的 49 个 npm 包及样式入口 Tailwind CSS |

合计 301 条，引用 169 份去重文本。依赖图是核对起点，不能证明所有候选项都被链接，也不能发现每个原生库中的嵌套素材。编译工具、开发依赖、其他平台专用依赖和用户另行提供的运行环境不在此计数中。

## 发行前复核

1. 固定候选提交、目标平台及锁文件。在已准备依赖的 Windows x64 环境下运行以下命令，比较包名与版本。结果包含本项目工作区包，核对外部依赖时将其排除。

   ```powershell
   cargo tree --frozen --manifest-path src-tauri/Cargo.toml --features personal --edges normal,no-proc-macro --prefix none --format "{p}"
   cargo tree --frozen --manifest-path src-tauri/crates/ssh-transport/Cargo.toml --features live-only --edges normal,no-proc-macro --prefix none --format "{p}"
   ```

2. 使用发行时的 Vite 配置检查每个输出代码块的模块路径，提取实际贡献代码的 npm 包并匹配 package-lock.json。另查 CSS、字体、图片、图标与生成代码。不能只根据 npm 的 dev 标记决定分发清单。
3. 逐项核对包内 LICENSE、COPYING、NOTICE 和附带的声明。缺少文件的组件已在清单开头列出补充来源。当前 `react-remove-scroll-bar 2.3.8` 的 npm 包未附独立许可文件，该版本的 package.json 将作者列为 Anton Korzunov，许可字段和 README 均注明 MIT。清单 L164 收录[项目后来提供的 MIT 文本](https://github.com/theKashey/react-remove-scroll-bar/blob/7301c160fda44cb8cf2b9fdfde61efad35736196/LICENSE)，署名与包元数据一致。此文件晚于 2.3.8，未能取得该版本原始许可文件。
4. [option-ext 0.2.0 源码](https://crates.io/api/v1/crates/option-ext/0.2.0/download)的归档校验值见清单开头及 Cargo.lock。若分发时修改该组件，须同步准备相应版本的源码和获取说明。参阅 [MPL 2.0 第 3.2 节](https://www.mozilla.org/en-US/MPL/2.0/)及 [Mozilla FAQ](https://www.mozilla.org/en-US/MPL/2.0/FAQ/)。
5. 本次 x64 静态加载库已与 [Microsoft.Web.WebView2 1.0.3296.44](https://www.nuget.org/packages/Microsoft.Web.WebView2/1.0.3296.44) 内的 build/native/x64/WebView2LoaderStatic.lib 逐字节比对，摘要及该包的 LICENSE.txt、NOTICE.txt 已收录。重新构建时核对所用版本，另行核查 SQLite、Zstandard、应用图标和展示素材。Rust 绑定的许可不能替代原生加载器的分发条款。参阅 [SQLite 声明](https://www.sqlite.org/copyright.html)、[WebView2 分发说明](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution)和 [Apache 2.0 第 4 条](https://www.apache.org/licenses/LICENSE-2.0)。
6. v1.0.0 打包工具检查许可版本和索引引用，将 THIRD_PARTY_NOTICES.txt 纳入 ZIP 和 SHA256SUMS。发行前按实际构建再核对并解压复查。旧的内部测试 ZIP 不包含这份清单。

依赖、编译选项或目标平台变化后重新核对。请勿将个人工具目录、缓存或本地路径写入公开清单。
