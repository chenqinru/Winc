# Winc SVN 内置插件与二开维护说明

本仓库基于 [DEEIX-AI/Winc](https://github.com/DEEIX-AI/Winc) 维护，内置独立实现的 Subversion（SVN）版本控制插件 `extensions/winc-svn`。插件采用独立 Rust 项目（不改动根 `Cargo.toml` / `Cargo.lock`），通过 Content-Length JSON-RPC 与宿主通信，并调用本机 `svn` 命令行工具。

## 功能概览

- **多仓库与 Git 并存**：自动识别工作区中的单个或多个 SVN 工作副本，支持与 Git 仓库同窗共处、手动添加/移除工作副本、独立管理外链（`svn:externals`）及检出新工作副本。
- **变更列表与提交**：
  - 侧栏状态徽标、按仓库与变更列表（changelist）分组、勾选部分文件提交、支持平铺与目录树视图切换及一键全部折叠/展开。
  - 支持 `⌘↩` / `Ctrl+Enter` 快捷键提交，以及复用 Winc AI 模型与密钥设置的 **AI 生成提交说明**。
  - 支持 `svn update`、检查远端更新（`svn status -u`）、清理（`svn cleanup`）、还原、删除、忽略规则编辑（`svn:ignore`）与文件对比。
- **编辑器追溯与局部还原**：默认在当前行末尾显示 SVN 作者、修订号和日期，可点击打开修订日志。插件设置 `inlineBlame` 可关闭自动提示。点击行号旁的改动色条可预览、跳转到相邻改动、还原该处或打开整文件对比。局部还原可以用 `⌘Z` / `Ctrl+Z` 撤销。
- **日志审查、快速查找与增量导出**：
  - 全宽停靠面板（SVN 日志与紧凑单行 SVN 输出）支持筛选作者/版本号/关键字、轻量分页加载、多选修订（`Shift` / `⌘` / `Ctrl`）聚合查看变更文件，并可一键移至编辑区标签页或移回底栏。
  - 变更文件详情支持目录树自动折叠单链目录，以及 JetBrains 风格快速键入查找与高亮。
  - 支持将单条或多选修订的变更文件**按目录结构导出为 `.zip` 压缩包**（弹出系统原生「另存为」对话框，直接从 SVN 历史修订读取真实内容并按工作副本相对路径打包，跨多仓库自动按仓库分顶层目录；含删除文件时自动在包根目录生成 `DELETED_FILES.txt`）。
- **原生冲突合并**：文本冲突（含同时存在文本冲突与属性冲突 `.prej` 的文件）接入 Winc 原生三窗格合并编辑器，「完成合并」后自动保存结果并执行 `svn resolved`；树冲突、纯属性冲突与二进制冲突弹窗明确标明冲突类型，支持常见传入编辑/删除处理或手动调整后标记已解决。
- **状态栏与认证**：状态栏显示当前活动文件所属 SVN 仓库的分支/修订号、本地改动与远端更新摘要；HTTPS 仓库支持证书信任确认与 SVN 本地凭据缓存。

## 环境要求与安装提示

- 本机需安装 **Subversion 1.10 或更新版本**。插件默认从系统 `PATH` 查找 `svn`，也可在插件设置中指定绝对路径；macOS 会额外查找常见 Homebrew 与 MacPorts 安装目录。
- 本分支的更新源只使用个人 fork 的 GitHub Releases。配置自有签名密钥后，macOS、Windows 安装版和 Linux AppImage 支持应用内更新。无密钥的构建可从本仓库 Releases 下载更新。独立发布工作流关闭了官方遥测地址。
- **macOS 首次启动**：预构建 `.dmg` 使用 ad-hoc 签名、未经 Apple 公证，如系统提示“已损坏”或无法验证开发者，可在拖入 `/Applications` 后执行：
  ```sh
  xattr -dr com.apple.quarantine /Applications/Winc.app
  ```

## 本地构建与验证

```sh
cargo test --locked --manifest-path extensions/winc-svn/Cargo.toml
cargo test --locked -p winc-editor --lib
cargo test --locked -p winc-app --lib
```

真实仓库测试使用系统 `svn`、`svnadmin` 和 `svnserve`，在临时目录和回环端口运行。各平台内置插件打包位置如下：

- **macOS**：`winc.app/Contents/Resources/plugins/winc.svn`
- **Windows / Linux**：可执行文件同级目录 `bundled-plugins/winc.svn`（Windows 打包脚本自动将清单入口切换为 `winc-svn.exe`；Linux 发布流程在官方 glibc 基线容器内构建并打包到 deb、AppImage、RPM 和 Arch 包）

本地开发调试与插件清单校验：

```sh
cargo build --locked -p winc
bash extensions/winc-svn/scripts/build.sh aarch64-apple-darwin target/debug/bundled-plugins/winc.svn
target/debug/winc plugin check target/debug/bundled-plugins/winc.svn
```

## 三端自动构建与发布

独立工作流位于 [.github/workflows/svn-release.yml](../../.github/workflows/svn-release.yml)。默认采用混合发布，GitHub Actions 构建 Windows、Linux 和六个远端服务程序，本机补齐 macOS arm64 和 x64 安装包。

- **推送代码并打标签自动发布 Release**：推送形如 `v0.4.0-svn.3` 的标签会自动构建 Windows 和 Linux 并创建 GitHub Release 与 `SHA256SUMS.txt`：
  ```sh
  # 1. 推送代码到个人 fork
  git push origin dev

  # 2. 打标签并推送，触发 CI 构建与 Release 发布
  git tag v0.4.0-svn.3
  git push origin v0.4.0-svn.3
  ```
- **手动触发构建**：选 `targets=macos` 或勾选 `include_macos` 可让 GitHub Actions 构建 macOS。勾选 `include_arm64_linux_windows` 可增加 Windows 和 Linux ARM64。标签触发会发布 Release，分支试构建只上传 Artifacts。

### 本机补齐 macOS 安装包

1. 检出已发布的 SVN 标签。下载同一标签的六个 `winc-server-<构建版本>-<System>`，或下载同一次 CI 的远端服务 Artifacts。按 `target/remote-server/winc-server-<System>` 放好，用 `node release/common/servers.mjs manifest --dir target/remote-server` 生成 `WINC_REMOTE_SERVERS`。
2. 使用与 CI 相同的 `WINC_BUILD_VERSION`、`WINC_UPDATE_CHANNELS`、`WINC_UPDATE_PUBLIC_KEY`、`WINC_REMOTE_SERVERS_URL` 和 `WINC_REMOTE_SERVERS`，设置 `WINC_TELEMETRY_ENDPOINT=off`。对 `aarch64-apple-darwin` 和 `x86_64-apple-darwin` 分别构建 `winc` 和 `winc-pty`，设置 `SIGNING_MODE=adhoc`，用 `release/macos/package.sh` 的 `app` 和 `dmg` 阶段打包，再运行包内的 `winc plugin check` 和 `release/macos/verify.sh`。
3. 启用签名更新时，用与 CI 相同的私钥和标签运行 `node extensions/winc-svn/scripts/release-updates.mjs sign macos-arm64 <产物目录>` 和 `sign macos-x64 <产物目录>`。脚本同时调用 Sparkle 核验 DMG 与 appcast 签名。
4. 用 `gh release upload` 将两份 DMG 与对应 appcast 上传到该标签。根据 Release 全部资产重新生成并覆盖 `SHA256SUMS.txt`，清单不包含自身。核对下载文件与清单后，三端发布齐全。

### 用自有密钥启用应用内更新

1. 在仓库外生成一份 Ed25519 签名种子。以下命令需要 Node.js 和 GitHub CLI，不需要 Apple Developer ID 或付费服务。请保管好密钥文件，以后的版本继续用同一把密钥签名。

   ```sh
   umask 077
   key_dir="$HOME/.config/winc-fork"
   mkdir -p "$key_dir"
   (set -C; node --input-type=module -e 'import { randomBytes } from "node:crypto"; console.log(randomBytes(32).toString("base64"));' > "$key_dir/update-key")
   ```

2. 把这份文件设为**个人 fork** 的 Actions 仓库 Secret `WINC_UPDATE_PRIVATE_KEY`。可在 GitHub 的「Settings → Secrets and variables → Actions」添加，也可将下面的仓库名换成自己的 fork 后通过标准输入设置。

   ```sh
   gh secret set WINC_UPDATE_PRIVATE_KEY --repo OWNER/Winc < "$key_dir/update-key"
   ```

3. 推送新标签。工作流把 `v0.4.0-svn.3` 映射到 `WINC_BUILD_VERSION=0.4.0.3`，保留根 `VERSION`。标签修订号 `N` 从 1 到 255，前三段各不超过 255。版本按数字段递增，例如 `0.4.0 < 0.4.0.3 < 0.4.0.4 < 0.4.1.1`。Windows MSI 只比较三段，因此将第三段存为 `上游修订号 × 256 + N`。无标签的构建仍使用根 `VERSION`。

4. 启用密钥后，CI 默认发布 Windows x64 和 Linux x64 两份签名 appcast，本机再上传 macOS arm64 和 x64 的两份 appcast，合计四份。手动勾选 `include_arm64_linux_windows` 时增加两份。客户端从 `https://github.com/OWNER/Winc/releases/latest/download` 查找 appcast，校验内置公钥对应的签名后再从该标签下载安装包。请确保签名发布处于本仓库的 Latest Release。macOS 首次安装仍按 Release 说明处理隔离属性，后续可直接在应用内升级。Windows 便携版与 Linux deb、RPM、Arch 包沿用下载或包管理器更新。

Release 同时发布对应版本的 SSH 远端服务程序。启用更新的应用从自己的标签下载服务程序，再按包内记录的哈希校验。

分支试构建和未配置 Secret 的标签构建不产生 appcast，应用内更新也保持关闭。已发布且内置旧公钥的版本无法验证新密钥签出的更新。换密钥后需手动安装一版含新公钥的包。启用签名之前的旧版也需先手动升级一次。

## 同步上游

已配置 `upstream` 指向官方仓库时，可用 `git fetch upstream` 拉取更新，再在 `dev` 上运行 `git merge upstream/dev`。按以下入口核对宿主补丁和测试，并用 `git diff upstream/dev -- Cargo.toml Cargo.lock VERSION LICENSE NOTICE '.github/workflows/release*.yml'` 确认这些文件与上游一致。

| 补丁 | 同步位置 |
| --- | --- |
| P1 内置加载和授权 | 插件目录、目录枚举、贡献收集、进程激活和插件设置 |
| P2 文件监听 | `workspace/watch.rs` 的事件筛选 |
| P3 原生合并 | Code Plugin 的 `winc/openMerge` 与 `winc/mergeResolved`，以及 `app/git/merge/external.rs` 的外部合并入口 |
| P4 页面显隐、徽标与导航 | 侧栏 `winc/setPageVisible`、通用 `winc/setScope` 与 `when.inScope`（进程报告根路径和排除路径，按目标最近的祖先匹配）、上游原生 `winc/setBadge`、状态栏图标与活动编辑器事件、编辑区/停靠页互转、切项目关闭停靠页、全宽页面 `width: "full"` 与横排 `center: true` 垂直居中 |
| P5 树控件与快捷交互 | 协议节点、树行布局、快速键入查找与高亮、`winc/submit` 提交快捷键、鼠标与键盘事件、原生菜单、插件页局部重绘的命中区保护、`winc/saveFile` 另存为弹窗、`winc/showInput` 可选 `label`、AI 提交说明协议。通用插件树的箭头、勾选框与图标按原生 Git 提交面板对齐。 |
| P6 应用打包 | macOS 应用包、Windows 便携包和两个安装器（NSIS / WiX）、Linux 发布工作流及安装包 |
| P7 编辑器版本标记 | `winc/setLineMarks` 可选 `baseline: {text, title}`，按文档和插件保存。字段缺省时保留原基准，`null` 清空。宿主通过 `capabilities.limits.lineBaselineBytes` 公布支持和上限，并在 `app/git/changes.rs` 用基准计算原生改动浮窗和概览标尺。仅传 `marks` 继续显示原有色条。已有插件行标记或当前行有插件行尾文字时，`app/git/blame.rs` 隐藏 Git 行尾追溯。 |
| P8 通用确认框 | `winc/showConfirm` 复用宿主提示框，支持多行 `detail`、自定义 `confirm` 按钮和 `destructive` 样式。回复为 `{confirmed: boolean}`。与现有插件询问共用交互授权和占用检查，取消请求或插件结束时关闭对应确认框。SVN 通过 `capabilities.requests` 检测支持，旧宿主回退到 `winc/showPick`。 |
| P9 独立更新发布 | `crates/winc-version` 和 `release/common/version.mjs` 支持 `WINC_BUILD_VERSION`。插件宿主版本范围兼容四段数字。通用更新器跟随 HTTP 跳转并可配置手动下载页。独立工作流和 `scripts/release-updates.mjs` 负责 fork 版本映射与 appcast 签名，复用原生 Sparkle、Windows 安装器和 Linux AppImage 更新机制。 |

### 非 SVN 宿主微调（上游解决后可移除）

代码位置统一标注 `FORK-TWEAK(T*)`，可通过 `rg FORK-TWEAK` 快速定位全部微调点：

| 编号 | 微调 | 提交 | 文件 | 移除条件 |
| --- | --- | --- | --- | --- |
| T1 | 去掉多仓库 Git 当前活动仓库的淡蓝底色 | `7a61d51d7` | `crates/winc-app/src/view/git/commit/others.rs` 将 `current_fill` 改为 `alpha(0.0)` | 上游取消该底色或提供配置开关后，还原为上游实现。 |
| T2 | Java 本地词法高亮补齐 `@` 注解（`Decorator`）与全大写常量（`Constant`） | `1fe457c1a` | `crates/winc-syntax/src/limn_tokens.rs`、`crates/winc-syntax/src/tests/repairs.rs` 和 `crates/winc-syntax/languages/tests/java/` | 上游 `winc-syntax` 或 `limn-hl` 原生支持 Java 注解与常量的词法高亮后，移除本地补丁。 |
| T3 | 提高 Git 提交面板增删行数（`+N −M`）的颜色浓度 | `cd4a11ce8` | `crates/winc-app/src/view/git/commit.rs` 将 `STAT_INK` 从 `0.6` 改为 `0.85` | 上游提高增删行数的对比度或提供颜色浓度配置后，还原为上游实现。 |

上线前建议在各系统打开含两个 SVN 工作副本和一个 Git 仓库的工作区，检查内置启动、侧栏显隐、外部更新、中文路径、提交、AI 生成提交说明和历史日志。对 HTTPS SVN 测试证书确认和 SVN 自身缓存，对文本冲突检查「完成合并」保存结果并清除 SVN 冲突状态。目录结构冲突可保留当前结构或标记已解决；常见的更新冲突支持采用传入的删除或编辑，其他结构变动由用户先调整实际文件再标记已解决。

同步记录

- `0.4.0`（上游 `9ca0249d6`，125 个新提交）。合并解决了 10 个宿主冲突文件，共用上游的控件、图片菜单、幽灵文本、可关闭标签页和面板边距，并保留日志全宽、显式整行居中、树菜单和键入查找。三端独立发布继续使用上游的源提交校验和 Linux glibc 基线，校验实际打包的 `plugin.json`。Windows 验证覆盖两个安装器和便携包中的 SVN 文件，Linux 打包脚本从暂存目录读取内置插件，官方工作流与上游一致。
- `cd67936` 临时检出演练。合并 `hidden.rs` 时同时保留了上游插件市场封禁判断及内置目录授权逻辑。
