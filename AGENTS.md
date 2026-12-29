# Winc SVN Fork 开发约束与边界

本仓库是 [DEEIX-AI/Winc](https://github.com/DEEIX-AI/Winc) 的社区二开分支，目标是提供完整内置的 Subversion（SVN）支持，同时长期保持与上游低冲突同步。所有修改必须遵守以下硬边界。

## 1. 架构与依赖边界

- **插件隔离**：SVN 业务逻辑、依赖与测试全部放在独立 Rust 项目 `extensions/winc-svn/`（拥有独立的 `Cargo.toml` / `Cargo.lock`）。
- **根依赖零改动**：根目录 `Cargo.toml` 和 `Cargo.lock` 必须保持与上游 **0 diff**。
- **宿主最小改动**：宿主（`crates/winc-app`、`crates/winc-editor` 等）仅提供通用、薄层插件协议与基础设施，禁止在宿主中硬编码 SVN 专属业务；尽量不侵入原生 `app/git/` 核心流程。
- **安全边界**：API Key 等凭据（如 AI 提交说明）只在宿主进程内使用，禁止透传给插件进程或写入日志。

## 2. 上游同步与发布边界

- **远程配置**：`upstream` 指向 `https://github.com/DEEIX-AI/Winc.git`，`origin` 为个人 fork。同步上游前先核对 `extensions/winc-svn/README.md` 中的宿主补丁清单（P1–P9）。同时核对该 README 中的「非 SVN 宿主微调」清单，若上游已解决，则移除相应的本地补丁和清单条目。
- **禁止修改的上游文件**：不修改 `VERSION`、`LICENSE`、`NOTICE` 及官方 `.github/workflows/release*.yml`。
- **文档边界**：根目录 `README.md` 与 `README.zh-CN.md` 仅保留顶部 1 行分支说明与链接；详细功能、构建和同步文档统一维护在 `extensions/winc-svn/README.md`。
- **独立发布和更新**：三端使用 `.github/workflows/svn-release.yml` 发布 `v主.次.修订-svn.N` 标签。禁止从官方 `winc.si` 通道更新。只有个人 fork 的发布工作流配置了自己的 `WINC_UPDATE_PRIVATE_KEY` Secret，才为标签构建注入公钥和本仓库 GitHub Releases 通道。分支试构建和无密钥的标签构建默认关闭更新。私钥仅用于签名相关步骤，不得进入编译环境、日志或发布产物。

## 3. 打包与资源同步清单

- **图标增删必查 WiX**：每次在 `extensions/winc-svn/icons/` 新增、重命名或删除 `.svg` 文件，必须同步更新 `release/windows/installer.wxs`（macOS、Linux 与 Windows NSIS 已按目录/通配打包与清理，唯独 WiX 需逐个声明文件）。
- **多语言与清单**：修改 UI 文案时同步更新 `extensions/winc-svn/locales/en-US.json` 与 `zh-CN.json`，不留未使用的 key；变动插件配置/命令/菜单时校验 `extensions/winc-svn/plugin.json`。

## 4. UI 与交互约定

- **对齐原生 Git**：列表默认视图、目录树/平铺切换的全局偏好、静音分组标题、无边框快速搜索胶囊、`⌘↩` / `Ctrl+Enter` 提交交互等尽量与 Winc 原生 Git 保持一致。
- **渲染与命中区**：涉及侧栏/停靠页/编辑区插件页面渲染或增量重绘（`FrameDamage`）时，确保光标闪烁等局部重绘不会破坏插件页命中区或引发 hover 闪烁。

## 5. 改动后必跑校验

```sh
# 1. SVN 插件测试与静态检查
cargo test --locked --manifest-path extensions/winc-svn/Cargo.toml
cargo clippy --locked --manifest-path extensions/winc-svn/Cargo.toml --all-targets

# 2. 宿主核心测试
cargo test --locked -p winc-editor --lib
cargo test --locked -p winc-app --lib

# 3. 根依赖零差异确认（若有 upstream/dev 可替换为 upstream/dev）
git diff origin/dev -- Cargo.toml Cargo.lock
```

涉及插件清单、图标或打包脚本改动时，还需打包并用 `winc plugin check <打包后的 winc.svn 目录>` 确认 `0 errors, 0 warnings`。

## 6. 本地开发与预览实例约定

- **使用标准 `target/` 预览包与真实用户配置**：本地预览一律直接构建并启动标准的 `target/<target>/release/bundle/macos/winc.app`（沿用正常 `HOME` 和用户本机 `~/Library/Application Support/Winc/` 中的主题、插件与设置）；**禁止**在 `/tmp` 下另造改名应用包（如 `Winc ... Preview.app`）或用隔离的空 `HOME` 启动常规预览（除非明确在做隔离安装/更新 PoC 实验），避免打开后配置全空。
- **单实例预览，禁止多开**：本地开发或验收启动 Winc 预览包（`target/` 下的构建产物）时，**始终只保留 1 个预览实例**，不要反复通过 `--new-instance` 启动多个 App 窗口。
- **已有预览实例时改完自动刷新**：代码改动并通过校验后，若检测到当前已运行来自本仓库 `target/` 的预览实例，默认原地覆盖更新并重启这唯一一个预览实例（沿用其当前打开的工作区，注意**不要**关闭用户日常运行的 `/Applications/Winc.app`）；若当前未运行任何 `target/` 预览实例，则不主动拉起新窗口，除非用户要求预览。
- **仅改插件时的轻量更新与补签**：如果只改动了 `extensions/winc-svn/` 且宿主无变化，优先只重新构建并覆盖当前预览包内的 `winc.svn` 目录（macOS 上覆盖后须补执行 `codesign --force --deep --sign - <预览 winc.app>` 保持应用包密封资源签名有效，避免外置宗卷 TCC 权限无法记住），再重启该预览实例；临时预览工作区尽量复用同一目录，结束后及时清理。
