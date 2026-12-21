# 构建指南

## 依赖

| 组件 | 版本 / 说明 |
| --- | --- |
| Rust | `rust-toolchain.toml` 锁定 1.97.1 |
| Node.js | 20+ |
| 7-Zip | 仅构建期解包官方安装包，推荐 `7zz` 或 `7z` |
| WebKitGTK | 4.1（开发包） |
| GTK | 3.x 开发包 |
| xkbcommon | 开发包（键盘布局映射） |

发行版安装示例：

```bash
# Arch Linux
sudo pacman -S --needed base-devel rust nodejs npm 7zip \
  webkit2gtk-4.1 gtk3 libxkbcommon libappindicator-gtk3

# Ubuntu 24.04 / Debian 13
sudo apt install build-essential pkg-config libssl-dev nodejs npm 7zip \
  libwebkit2gtk-4.1-dev libgtk-3-dev libxkbcommon-dev libayatana-appindicator3-dev librsvg2-dev patchelf

# Fedora
sudo dnf install gcc gcc-c++ make pkgconf-pkg-config openssl-devel nodejs npm 7zip \
  webkit2gtk4.1-devel gtk3-devel libxkbcommon-devel libappindicator-gtk3-devel librsvg2-devel
```

## 获取官方前端

官方前端来自 Windows 安装包，**不进入 git**。同步、契约、前端准备、开发、构建与打包命令支持 `--region cn` 和 `--region global`，省略时使用 CN。以下示例更新 CN 锁并静态提取：

```bash
npm ci
npm run upstream:update      # 等价于 node scripts/sync-upstream.mjs --update-lock
```

只想使用已锁定版本（不更新 `upstream-cn.json`）：

```bash
node scripts/sync-upstream.mjs
```

| 区域 | 来源锁 | 原始前端 | 缓存、暂存与提取报告目录 | 契约快照 |
| --- | --- | --- | --- | --- |
| cn | `upstream-cn.json` | `frontend/` | `.work/` | `tests/contracts.json` |
| global | `upstream-global.json` | `.work/global/frontend/` | `.work/global/` | `tests/contracts-global.json` |

`assets:sync` 按本区锁校验大小和 SHA-256。仅 `upstream:check` 和 `upstream:update` 查询本区活动配置与版本指针，拒绝跨区来源和重定向。更新时从本区清单下载，记录 Tauri 签名字段（不独立验签），计算新摘要，同版本内容变化会中止。同步在暂存目录静态提取并检查入口区域与计数环境，再切换本区前端、写入 `upstream-extraction.json`，最后原子替换需更新的锁。失败时只回滚本区，回滚失败则保留备份并提示恢复位置。

```bash
npm run upstream:check -- --region global
npm run upstream:update -- --region global
# 离线复盘使用已锁定的本地安装包，无须执行上面的联网命令
npm run assets:sync -- --region cn --installer /path/to/cn-setup.exe
npm run assets:sync -- --region global --installer /path/to/global-setup.exe
npm run contract:check:all
```

`--update-lock` 遇到与当前锁定版本相同但安装包大小或 SHA-256 已变化的资源时会直接拒绝并提示核对官方发布与版本号，不会替换 frontend、锁文件或提取报告；同版本且内容一致时允许更新锁中的 URL、签名等元数据，版本号变化时按新版本正常更新。

手动提取（已有安装包时）：

```bash
node scripts/extract-assets.mjs \
  --installer "/path/to/WuwaTappo-cn_${VERSION}_x64-setup.exe" \
  --sevenzip "$(command -v 7z)" \
  --output frontend
```

脚本不会执行安装包，只解析 PE 中 Tauri 嵌入的 Brotli 资源表，并校验静态引用完整性。

## 准备并构建

在仓库根目录运行。以下命令以 GLOBAL 为例，构建 CN 时把 `global` 改为 `cn`。无参数命令兼容 CN，发布时显式指定区域。

```bash
npm run assets:sync -- --region global
npm run build -- --region global
npm run package -- --region global
VERSION="$(node -p "require('./package.json').version")"
(cd dist && sha256sum -c "wuwa-tappo-linux-global-${VERSION}-x86_64.tar.gz.sha256")
```

`build` 会从本区官方图标生成图标集，校验本区契约，准备嵌入前端并通过 Tauri CLI 生成 release 二进制和 deb。开发运行使用 `npm run dev -- --region global`。GLOBAL 功能限制见[故障排查](troubleshooting.md)。

| 构建项目 | CN | GLOBAL |
| --- | --- | --- |
| 嵌入前端 | `build/frontend/` | `build/global/frontend/` |
| 图标 | `src-tauri/icons/` | `build/global/icons/` |
| Cargo target | `src-tauri/target/` | `src-tauri/target/global/` |
| 可执行文件 | `wuwatappo-linux` | `wuwatappo-global-linux` |
| tar.gz 前缀 | `wuwa-tappo-linux-` | `wuwa-tappo-linux-global-` |

二进制位于对应 target 的 `release/`，deb 位于 `release/bundle/deb/`。可以用二进制的 `--build-info` 参数离线查看编译身份。打包检查本区锁、快照、前端和图标指纹与二进制记录是否一致，拒绝占位页、错区及陈旧产物。校验失败时重新执行本区 `build`，不要手改 `identity.json`。

### 直接使用 Cargo

先执行本区的 `prepare:frontend`。CN 保持默认 Cargo 命令。GLOBAL 必须同时指定区域和独立 target，直接 Cargo 输出使用 crate 名称 `wuwatappo-linux`，仅用于本地编译验证。生成带独立文件名的 GLOBAL 安装包请用上面的 `npm run build`。

```bash
npm run prepare:frontend -- --region global
WUWA_REGION=global CARGO_TARGET_DIR="$PWD/src-tauri/target/global" \
  cargo test --locked --manifest-path src-tauri/Cargo.toml
WUWA_REGION=global CARGO_TARGET_DIR="$PWD/src-tauri/target/global" \
  cargo build --release --locked --manifest-path src-tauri/Cargo.toml
```

在有 X11 的环境下，可用相同的区域和 target 环境变量执行 `cargo run --locked --manifest-path src-tauri/Cargo.toml --example identity_probe`。探针在临时 HOME 中验证应用路径和自启动项，不需要登录。

默认 Rust 测试不访问官方服务。以下命令显式运行本区 TCP 诊断、Engine.IO 3 握手和重新连接测试，仅连接编译时指定的主机。先准备对应区域前端。

```bash
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib live_regional_ -- --ignored
WUWA_REGION=global CARGO_TARGET_DIR="$PWD/src-tauri/target/global" \
  cargo test --locked --manifest-path src-tauri/Cargo.toml --lib live_regional_ -- --ignored
```

GLOBAL deb 额外安装 `/usr/share/applications/wuwa-tappo-global-auth.desktop`。GLOBAL 源码构建后用 `./install.sh --region global --register-callback` 注册本地 release 二进制。请勿同时使用不同副本接收回调。

deb 适合发行版打包测试；它不会把用户加入 `input` 组，安装后需手动执行 `sudo usermod -aG input "$USER"` 并重新登录。桌面菜单直接启动时，二进制会自行设置透明窗口所需环境变量。

### 没有官方资源时只做编译检查

```bash
npm ci
npm run scaffold           # 写入占位页和占位图标（不覆盖已有文件）
npm test
npm run test:rust
```

`scaffold` 只用于本地开发和编译检查，打出的包无法显示官方界面。
没有 `frontend/` 时，`npm test` 会跳过“官方前端静态引用完整性”这一项并打印 skip 原因；发布前必须在已提取官方资源的环境重新运行，让它真实执行。

## 前端补丁

补丁集中在 `scripts/frontend-patches.mjs`：

| 补丁 | 目的 |
| --- | --- |
| `verifySocketTarget` | 核对本区 Socket.IO 地址、路径和 websocket transport |
| `patchNetworkDiagnostics` | 限定诊断中的活动配置来源及资源指针，禁止重定向 |
| `patchMainTitle` | 保持主窗口标题与本区桌面项一致 |
| `patchDomesticSdkUrls` | 仅 CN。把官方协议相对 SDK 地址改为 HTTPS，适配 `tauri://localhost` |
| `patchCookieStorage` | WebKitGTK 不向 `tauri://` 暴露 JavaScript Cookie；把登录 token 镜像到同源 LocalStorage，重启后仍能恢复登录 |
| `patchLoginReady` | 登录窗口监听器挂载后回报 `login_window_ready`，消除首帧竞态 |
| `patchRelaunch` | 重启改走原生命令，避免 process 插件在主线程同步拆除 WebKitGTK 导致卡死 |
| `patchSessionRestore` | 仅 CN。冷启动网络未就绪时对传输失败最多尝试 3 次；鉴权拒绝仍立即登出 |
| `patchGlobalAuth` | 仅 GLOBAL。在注册深链监听前后读取回调。恢复登录时仅对网络错误和超时再试两次，等待 1 秒和 2 秒，账号变化后停止重试 |
| `patchChestTimers` | 避免宝箱按钮停留在加载/灰色状态，并保留悬停与“总是展示宝箱”的倒计时行为 |
| `patchAbout` | 关于页标注所选区域及 Linux 社区移植身份，区分原 Windows 配置说明 |
| `patchIndexLanguage` | 仅 CN。`<html lang>` 设为 `zh-CN` |
| `patchPetCursor` | 把前端命令的光标 kind 镜像进 CSS 自定义属性，让 WebKitGTK 的重算结果与原生光标一致，停止桌宠手形闪烁 |

每个函数都会校验锚点数量，锚点不匹配时抛错。官方升级后先运行 `npm test` 与 `npm run prepare:frontend`，按报错更新锚点，不要静默跳过。

## 更新官方版本

```bash
npm run upstream:check     # 只检查新版本，不下载
npm run upstream:update    # 下载、校验、更新 upstream-cn.json、替换 frontend/
npm run inventory          # 根据 frontend/assets 重新生成 tests/contracts.json
npm run contract:check     # 校验快照与当前官方前端的契约和资源指纹一致
npm test                   # 前端补丁与脚本检查
cargo test --locked --manifest-path src-tauri/Cargo.toml  # 若出现未注册命令，Rust 契约测试会失败
```

1. 根据契约差异补 Rust 命令。快捷键表由 `src-tauri/src/shortcuts.rs` 提供
   （`get_app_shortcuts` / `set_app_shortcuts` / `set_shortcut_capture` 与 `app-shortcut` 事件）。
2. 检查 `prepare-frontend` 是否仍能命中全部锚点。
3. 在本地验证登录、面板、输入计数、快捷键和联机。
4. 更新版本号（`package.json`、`package-lock.json`、`src-tauri/Cargo.toml`、`src-tauri/Cargo.lock`、`tauri.conf.json`）。

`upstream-cn.json` 和 `upstream-global.json` 由 `sync-upstream` 维护，包含官方下载地址、大小、SHA-256 和 Tauri 签名，请勿手工编造。

## 契约快照校验

两区快照分别来自各自的官方前端静态盘点，记录命令、事件、调用证据、请求/响应/payload schema 与资源指纹，作为 Rust 实现必须对齐的契约基准。

```bash
npm run contract:check                              # 默认比对 frontend/assets 与 tests/contracts.json
npm run contract:check -- --region global
npm run inventory -- --region global              # 审核来源后重建 GLOBAL 快照
node scripts/verify-contract.mjs [--region cn|global] [assets 目录] [快照路径]  # 显式指定路径
```

校验会从官方前端重新盘点并按 `sourceApplication`、`runtimeConstants`、`bootContract`、`nativeAliases`、`commands`、`events`、`schema`、`evidence`、`version/fingerprint`、`dynamicCalls` 分组报告差异；完全一致时输出当前版本、命令与事件计数以及资源指纹。缺少所选区域的 assets 目录、契约快照缺失或不是合法 JSON 时校验直接失败并提示准备方式，不会跳过检查，也不会发起网络请求。

版本号取自本区锁，入口区域和计数环境从 JS 静态解析。盘点沿路由中的静态导入、字面量动态导入和再导出跟踪依赖，仅安装或卸载路由可达的模块归入 `windows-installer`。共享依赖保留桌面覆盖。更新快照时审查调用证据和手写 schema，排除密钥和真实账号数据。

资源指纹保存在 `sourceApplication.assetSha256`：递归读取 assets 目录内全部常规文件（忽略符号链接等非常规文件），按 POSIX 相对路径的 UTF-16 代码单元顺序排序后，对每个文件依次喂入 `相对路径`、`NUL`、文件内容的 SHA-256 十六进制、换行符，再整体计算 SHA-256。结果不受 locale、文件时间戳或平台路径分隔符影响。

`contract:check` 报告差异时，先确认官方前端来源与差异类别：同一版本号下 `assetSha256` 不同说明官方前端文件内容发生变化；本区锁版本号已更新但前端未同步时，快照的版本号会不同而 `assetSha256` 保持不变。以 CN 为例，确认资源无误后运行 `npm run inventory`（等价于 `node scripts/inventory-contract.mjs frontend/assets tests/contracts.json`）重新生成 `tests/contracts.json`，按差异更新 Rust 命令、事件或盘点逻辑，再运行 `npm run contract:check` 与 `npm test`。

## 中国大陆网络

仓库默认使用 crates.io。若访问缓慢，可本地创建 `src-tauri/.cargo/config.toml`（该文件已被 git 忽略）：

```toml
[source.crates-io]
replace-with = "rsproxy-sparse"

[source.rsproxy-sparse]
registry = "sparse+https://rsproxy.cn/index/"

[net]
retry = 5
```

npm 可设置 `npm_config_registry=https://registry.npmmirror.com`，或使用 `npm ci --cache /tmp/npm-cache`。

## 发布

各区发布包由本地 `npm run package -- --region <cn|global>` 生成（见上文构建步骤），不包含账号数据或构建机缓存。发布前运行 `npm test` 与 `npm run test:rust`。分支策略、版本号位置与 Release Notes 格式见仓库根目录 `AGENTS.md`。
