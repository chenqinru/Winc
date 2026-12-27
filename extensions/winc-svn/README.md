# Winc SVN 上游同步与二开维护说明

SVN 实现位于独立 Cargo 项目 `extensions/winc-svn`。它通过 Content-Length JSON-RPC 与 Winc 交换消息，并调用本机 Subversion 1.10 或更新版本。应用包包含插件进程和资源。SVN CLI 可从系统 PATH 查找，也可在插件设置中填绝对路径。macOS 额外查找常见的 Homebrew 和 MacPorts 安装目录。

## 本地验证

```sh
cargo test --locked --manifest-path extensions/winc-svn/Cargo.toml
cargo test --locked -p winc-editor --lib
cargo test --locked -p winc-app --lib
```

真实仓库测试使用系统 `svn`、`svnadmin` 和 `svnserve`，用临时目录和回环端口。Windows 打包时，PowerShell 脚本把清单入口改为 `winc-svn.exe`。macOS 应用包从 `Contents/Resources/plugins` 加载。Linux 和 Windows 从可执行文件旁的 `bundled-plugins` 加载。Linux 发布流程在既有 glibc 基线容器里构建插件，再将相同产物放入 deb、AppImage、RPM 和 Arch 包。

开发时可先构建 Winc，再把插件布置到调试版可执行文件旁。安装目录可用 Winc CLI 校验。

```sh
cargo build --locked -p winc
bash extensions/winc-svn/scripts/build.sh aarch64-apple-darwin target/debug/bundled-plugins/winc.svn
target/debug/winc plugin check target/debug/bundled-plugins/winc.svn
```

## 同步上游

更新上游前保留 `extensions/winc-svn`，按下面的入口重放宿主补丁。先核对根 Cargo 文件的自定义差异，再运行上面的测试。

| 补丁 | 同步位置 |
| --- | --- |
| P1 内置加载和授权 | 插件目录、目录枚举、贡献收集、进程激活和插件设置 |
| P2 文件监听 | `workspace/watch.rs` 的事件筛选 |
| P3 原生合并 | Code Plugin 的 `winc/openMerge` 与 `winc/mergeResolved`，以及 `app/git/merge/external.rs` 的外部合并入口 |
| P4 页面显隐和导航 | 侧栏的 `winc/setPageVisible`，通过 `winc/runCommand` 打开插件自己的停靠页面 |
| P5 树控件 | 协议节点、树行布局、鼠标与键盘事件、原生菜单 |
| P6 应用打包 | macOS 应用包、Windows 便携包和两个安装器、Linux 发布工作流及安装包 |

上线前在各系统打开含两个 SVN 工作副本和一个 Git 仓库的工作区，检查内置启动、侧栏显隐、外部更新、中文路径、提交和历史。对 HTTPS SVN 测试证书确认和 SVN 自身缓存，对文本冲突检查「完成合并」保存结果并清除 SVN 冲突状态。目录结构冲突可保留当前结构或标记已解决。常见的更新冲突支持采用传入的删除或编辑，其他结构变动由用户先调整实际文件再标记已解决。

本次用上游 `dev` 的 `cd67936` 在临时检出中演练应用补丁。上游在 `hidden.rs` 补充了插件市场封禁判断，与 P1 的上下文重叠。演练保留了上游判断，并在其前面接入安装目录内置插件的授权分支。其他已跟踪文件的补丁可直接应用，根 Cargo 文件无需改动。
