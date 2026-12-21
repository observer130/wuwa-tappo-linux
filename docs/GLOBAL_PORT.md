# CN 与 GLOBAL 双版本移植调研及实施方案

基线为 dev 的 `e741024`，Linux 版本 `1.0.6-1`，两区 Windows x64 上游均为 `1.0.6`。本文是开发提案，当前发布仍只支持 CN。按仓库约定，实施计划单独存放在根目录，避免随 `docs/` 打进用户发行包。

**建议采用同一代码库、构建时选区、每区独立二进制和压缩包。** 保留 CN 现有安装身份与数据，GLOBAL 新建身份。最先验证的风险是浏览器登录能否安全回到已运行的主窗口，其次是 WebKitGTK 会话与联机。窗口、输入和计数实现可共用。语言由官方 GLOBAL 前端选择，无需按语言打包。

## 证据与复查办法

2026-12-21 只读查询官方公开配置。CN 根据 [锁文件](upstream-cn.json) 复核本地安装包摘要和 `npm run contract:check`。GLOBAL 经本次单独授权，从[官方下载页](https://download-wutheringwaves-wuwatappo.kurogames-global.com/download/en/) 的 page-config 和下载脚本定位活动配置与版本指针，读取清单的 `platforms.windows-x86_64`。只静态提取 NSIS 内 PE 的 Tauri 资源，未运行 Windows 程序，未登录或连接房间。

| 发现链 | CN | GLOBAL |
| --- | --- | --- |
| API 与活动配置 | [api-mc-wuwatappo](https://api-mc-wuwatappo.kurogames-global.com/api/common/activity-config) | [api-wutheringwaves-wuwatappo](https://api-wutheringwaves-wuwatappo.kurogames-global.com/api/common/activity-config) |
| `data.assets_host` | `https://mc-wuwatappo.kurogames-global.com` | `https://wutheringwaves-wuwatappo.kurogames-global.com` |
| 版本指针 | [latest_host.json](https://mc-wuwatappo.kurogames-global.com/app/json-host/latest_host.json) | [latest-global_host.json](https://wutheringwaves-wuwatappo.kurogames-global.com/app/json-host/latest-global_host.json) |
| 清单 | [latest.json](https://mc-wuwatappo.kurogames-global.com/app/version-json/latest.json?t=1796093550) | [latest-global.json](https://wutheringwaves-wuwatappo.kurogames-global.com/app/version-json/latest-global.json?t=1796093297) |
| 安装包 | `WuwaTappo-cn_1.0.6_x64-setup.exe` | [WuwaTappo-global_1.0.6_x64-setup.exe](https://wutheringwaves-wuwatappo.kurogames-global.com/app/913ef0c2-3449-4d82-89cd-cd345f3e749b/WuwaTappo-global_1.0.6_x64-setup.exe) |
| 字节数 | 202095328 | 202111712 |
| SHA-256 | `c6d9897a1ff42b214f6a15b2acd1e918dae4cfbc90cd38b7e6af240ba6da6323` | `ed5ea0871b1fca6cc86d41d7fe7e1e85fc7083cb937873669d212754e65ad72c` |
| assets 指纹 | `e086bf28321dc0c9964cd5dca31ec03df99015982378e851aee7aa506a3d3d9f` | `d75f6d8228e36db98a574f87acb36f4dad3fa3d593dfaef7ed1831935db42bfc` |
| 入口 | `index-xsA2MGQ8.js` | `index-0FdLwWnc.js` |

GLOBAL 资源域上的 CN 指针实测返回 404。清单给出 URL 和签名，本次按响应 Content-Length 核对大小，SHA-256 为本地计算并复核，未独立验证 Tauri 签名。可变清单仅用于发现，以上指纹用于标识样本。本次授权不改变后续下载或原生联网规则。

用已获准、已校验的本地 GLOBAL 样本复查，输出保持在 git 忽略目录。提取结果为 131 个文件、201 个静态引用。不要在原始前端上直接打补丁。

```bash
g=.work/global-study
node scripts/extract-assets.mjs --installer "$g/setup.exe" --sevenzip "$(command -v 7z)" --output "$g/frontend"
node scripts/inventory-contract.mjs "$g/frontend/assets" "$g/contracts.json"
npm run contract:check
```

最后一条只验证 CN。现有 inventory 从入口推导区域和计数环境，却从 `upstream-cn.json` 取版本，两区本次恰好同版。GLOBAL 版本以独立清单为准。按名称比较两份 JSON 的 commands、events，再比较 scopes、request、response、payload 和 callSites。脚本含手写 schema，需追到实际调用方，不能仅凭快照证明运行行为。

## 应用契约差异

| 静态盘点 | CN → GLOBAL | 对 Linux 的影响 |
| --- | --- | --- |
| 路由 | 9 → 9 | 7 个桌面窗口及安装、卸载路由一致 |
| 运行时应用命令 | 58 → 58 | 名称集合一致，保留 `ipc.rs` 的窗口范围和执行策略 |
| Windows 安装相关应用命令 | 9 → 11 | `get_preferred_system_ui_languages` 在安装页，`get_installed_app_locale` 在卸载页，无须给桌面进程增加这两项权限 |
| 插件命令 | 116 → 120 | 增加 `plugin:deep-link\|get_current` 和 dialog 的 open、save、message |
| 命名事件 | 70 → 71 | 增加 `deep-link://new-url`，payload 为 URL 字符串数组 |
| 动态调用点 | 19 → 19 | 数量相同，升级时仍须逐项审查 |
| 点击环境 | `cn-cn-prod` → `global-global-prod` | 六项公共命令的请求 schema 含不同环境常量，公共事件 payload schema 相同 |

六项为 `load_key_press_count`、`save_key_press_count`、`load_cumulative_click_count`、`save_cumulative_click_count`、`load_reset_click_archive`、`reset_local_data`。保留前端提供的环境及账号分桶。还要隔离 WebKit 数据、日志和重置目录，防止一个包清理另一个包。

盘点陷阱在于 dialog 包装模块 `index-C15AoDbh.js` 被标为 runtime，但唯一找到的导入者是安装页 `index-BT_yS7Ok.js`，用于选择目录。先改进模块可达性测试，不能据此开放文件对话框。相反，入口的 `ensureOverseasAuthDeepLink` 明确检查 `main`，必须打通桌面深链。

### HTTP、资源与联机

- 两区扫描 `assets/*.js` 中 get、post、put、delete、patch 调用的首个 `api/` 字面量或模板前缀，去掉前导斜杠，均为相同的 25 组方法与路径前缀，覆盖 UID 发码/登录、角色查询、续期、背包、合成、宝箱、房间等。动态后缀、鉴权要求、响应、服务器列表和账号互通性不能由此推定。沿用各自官方前端，禁止跨区重试或硬编码服务器。
- GLOBAL 浏览器登录分支在 `api/auth/player/query` 与 `api/auth/login` 传 `is_domestic=0`，包内也保留国内分支。可检出两区 SDK 和上报相关常量，字符串存在不代表一定执行。移植层不新增上报、HTTP 代理或额外请求。
- GLOBAL 主模块 `index-Cacuf2dR.js` 的 Socket.IO 使用 websocket transport，默认取本区 API 与 `/socket.io`，也能接收 wsUrl、socketPath。候选原生目标为 `wss://api-wutheringwaves-wuwatappo.kurogames-global.com/socket.io/`，须实测握手和重连。CN 继续只允许 `wss://api-mc-wuwatappo.kurogames-global.com/socket.io/`。若实测不同，停下核对官方证据。
- `scripts/websocket.js` 与 `src-tauri/src/socket.rs` 各有 CN 常量。`system.rs` 的诊断 API 固定 CN、资源按域后缀判断、region 仅判非空。按编译区域生成一致的精确主机配置，诊断也校验区域与 HTTPS 来源。保留 Rust 独立验证、端口及路径限制、查询串语义和日志脱敏，绝不转发 Origin、Cookie 或任意头。

### 登录与单实例

CN 的 KrSDK 表单、手机号和账号历史依赖特定 DOM。GLOBAL 入口的海外账号流程如下。

1. 主窗口初始化时先取 `get_current`，再监听 `deep-link://new-url`。登录时保存随机 state 及时间，通过 opener 打开[官方登录页](https://login-wutheringwaves-wuwatappo.kurogames-global.com/login/)，附带 state、scheme、lang。
2. 预期回调为 `wuwa-buddy://auth/callback` 加查询参数。官方前端校验待处理 state、15 分钟有效期和已消费标记。解析器接受多种写法，生产页面实际发出的形式仍需实测。保留原始编码并只交给 main。
3. `completeForeignBrowserLogin` 要求 access token 和 cuid，单独 code 会明确报错。后续由官方前端查询角色、处理选择和登录。不要在 Rust 换票、合成字段或保存回调。UID 登录与浏览器登录分开验收。

现有 `install.sh` 的 Exec 没有 URL 参数，`run.sh` 不转发参数，脚本 flock 和 Rust 实例锁都会挡住第二次启动。`lifecycle.rs` 重启还会复制进程参数。单加插件会漏掉热启动，直接透传又可能在重启时重放敏感 URL。

建议仅 GLOBAL 安装独立的 `x-scheme-handler/wuwa-buddy` 桌面入口，使用 %u 直达受控接收程序，绕开普通启动脚本的提前退出和 newgrp 命令拼接。优先验证 Tauri 深链插件与现有锁的兼容性。热启动经同用户、受限权限的本地 IPC 转交主实例，冷启动只在内存暂存到主窗口读取，覆盖取初始值与监听注册之间的竞态。保持原有锁和重启交接。拒绝异常 scheme、主机、路径、凭据、端口和超长输入，限制接收者，清除重启参数中的回调。桌面分派可能短时暴露 argv，接收进程应尽快退出，不经 shell、日志、磁盘队列或诊断输出传递凭据。处理未注册、其他应用占用、可移动包换目录与卸载后的失效入口，勿静默抢占默认处理器。

### 多语言与前端补丁

GLOBAL 的 `GLOBAL_LOCALE_OPTIONS` 提供九种界面语言。初始顺序为有效的 LocalStorage `wuwatappo-locale`、lang Cookie、浏览器语言列表、英语。仅有 zh-CN 时回退英语。ja、ko、zh-TW/HK/Hant 分别映射 jp、kr、tw。官方[词典指针](https://wutheringwaves-wuwatappo.kurogames-global.com/app/json-host/dict_host.json) 还列出 zh，不能据此把简中加到 GLOBAL 选择器。

| 界面 | 内部值 | 词典键 | 登录 SDK |
| --- | --- | --- | --- |
| 英、法、德、西、泰 | en、fr、de、es、th | 同内部值 | 同内部值 |
| 繁体中文 | tw | tw | zh-Hant |
| 日语、韩语 | jp、kr | jp、kr | ja、ko |
| 葡萄牙语 | pt | pt_br | pt-BR |

保留官方字典加载、字体与回退逻辑。关注 `cat-settings-locale`、`sync_native_menu` 以及隐藏后复用的窗口。Rust `menu.rs` 默认中文，GLOBAL 需要启动兜底并接受前端翻译覆盖。检查 WebKit 实际语言列表、离线启动、切换后重启、托盘、Dock、登录、关于与诊断，不把站点路径或系统语言当成服务区。

对原始 GLOBAL JS/CSS 逐文件调用 [现有补丁函数](scripts/frontend-patches.mjs)，仅在内存检查目标，未改写资源。结果如下。

| 补丁或注入 | 样本结果与处理 |
| --- | --- |
| Cookie、登录 ready、宝箱、光标 | 各有一个可修改目标。复查准备脚本的选择器和命中计数，验证 lang、infoToken 的写入、删除、续期与跨窗口同步 |
| 关于页、HTML lang | 关于页能命中但会写入 CN 中文标识，原始 HTML 为 en，现有函数会强制 zh-CN。拆分区域策略，GLOBAL 随官方语言显示社区来源，检查中文配置标题 |
| 国内 SDK、账号历史 | GLOBAL 也含两处协议相对 SDK 字符串，CN 区域保护会拒绝。保留保护，独立核实实际使用路径。不要默认注入依赖 KrSDK 表单的 `login-account-history.js` |
| 重启、会话恢复 | 两个原锚点均不命中。GLOBAL 使用 `invoke$1` 及入口里的具名会话逻辑。按实际调用重建唯一锚点，验证走 `restart_app`、仅传输失败重试、鉴权拒绝清理 |

## 实施顺序与完成标准

以下是建议拆分的短分支。各自从最新 dev 建立，执行仓库四项验证后以 --no-ff 合回。配置、命令行和包名均为提案。

### 1. 建立双区来源与契约基线

- 先经维护者确认修订 [AGENTS.md](AGENTS.md) 的 CN 唯一来源、原生端点和单资产发布条款。约束改为每次构建仅信任本区锁和本区精确端点，继续禁止远程业务前端、安装包执行和敏感数据入库。
- 在 `sync-upstream.mjs` 为有限枚举 cn/global 定义官方配置、资源根、指针、清单、文件名及独立锁。现有无参命令兼容 CN，发布入口显式选区。新增 `upstream-global.json` 走脚本生成和审核，安装包按锁校验大小和 SHA-256，更新失败只回滚本区。
- `inventory-contract.mjs`、`verify-contract.mjs`、npm 命令、Rust `ipc.rs` 测试同时改为选取对应锁和快照。核对入口区域、环境、版本、指纹，区分安装模块与运行时依赖。快照提交前审查调用证据，排除密钥和真实账号内容。
- **验收** 两区分别离线复盘，模拟版本不同、错区清单、重定向、错包、改动一个资源、缺失快照，错误必须阻断且不污染另一区。CN 旧快照与命令覆盖持续通过。

### 2. 独立构建与本地身份

- 单一构建入口向资源准备、Tauri 配置、Rust、注入脚本及打包传递同一区域。隔离原始资源、补丁输出、图标和 Cargo target，处理 `tauri.conf.json` 的 frontendDist、build.rs、generate_context! 以及直接 cargo 构建。记录编译区域、上游版本、指纹和 Linux 版本供打包核验，拒绝选择冲突或 scaffold。
- CN 保留 `dev.w33d.wuwatappo.cn.linux` 和原桌面 ID。GLOBAL 建议 `dev.w33d.wuwatappo.global.linux`，独立 executable、桌面 ID、图标、WMClass、窗口标题、日志、自启动与 deb 安装路径。逐项实测 WebKit 存储、缓存与目录权限，不能只根据 identifier 推断隔离。
- 默认建议允许并排安装，沿用跨区互斥的单实例锁，避免双重全局计数和快捷键冲突。两区运行冲突需明确提示，CN 占锁时不得向它转交 GLOBAL 回调。若要同时运行，另行确定输入与快捷键归属，再调整脚本和原生两层锁。
- **验收** CN → GLOBAL → CN 交替构建，互换产物须被拒绝。已有 CN 原位升级保留登录和计数，任一区退出、重置、卸载、自启动切换不改变另一区数据。验证直接启动、脚本、菜单、无托盘关闭和重启锁交接。

### 3. 先跑通 GLOBAL 登录，再验证业务和语言

- 在 GLOBAL 最小构建上优先做深链验证，涉及 `install.sh`、`run.sh`、`main.rs`、`lib.rs`、`single_instance.rs`、`lifecycle.rs`、capabilities 与日志脱敏。只启用已证实的插件权限，覆盖 tar、deb 及未安装桌面入口的提示。
- 用合成回调测冷/热启动、托盘隐藏、启动竞态、错误或过期 state、重复、取消、恶意参数、重启后不重放。检查日志与诊断无 URL、token、code、state 和账号标识。用获授权测试账号单独核实浏览器回跳、角色选择、UID 发码与登录、续期、退出、断网恢复。
- 落实补丁表与九语言矩阵，测试缺锚点和双命中都失败。验证分数缩放下长文本和字体、物理像素与 CSS 像素转换、XShape 命中、F9、手柄与鼠标计数。CN 登录历史和中文界面做回归。

### 4. 联机、诊断与跨区拒绝

- 按前述网络边界更新 JS 与 Rust，单测覆盖另一官方区、相似域、非 TLS、用户信息、非标准端口、错路径与敏感头。检验非目标 WebSocket 不进入原生代理。
- **验收** 两区分别验证活动配置、词典、诊断、账号信息、背包、房间创建与加入、断线重连、退出前保存计数和断开 Socket。真实服务结果独立记录为脱敏结论。未证实的登录或联机能力不得标为可用，无法等价实现的限制写入 `docs/troubleshooting.md`。

### 5. 双资产发布与用户文档

- 建议保留统一 Linux 版本、五处版本同步、一个 main 发布提交、一个 annotated tag 和一个 GitHub Release。上游版本各自锁定，允许不同步。Release Notes 沿用规定分类，每条标明适用区域，并列出两区上游版本。
- 建议资产为 `wuwa-tappo-linux-cn-<version>-x86_64.tar.gz` 与 `wuwa-tappo-linux-global-<version>-x86_64.tar.gz`。显式 CN 后缀会改变旧下载链接，发布前检查自动下载脚本并在说明中给出迁移示例。若须保持链接模式，可沿用 CN 旧名，GLOBAL 仍显式标区。
- `scripts/package-linux.sh` 当前只检查固定 release 二进制及磁盘入口，固定复制 CN 锁。改为校验编入二进制的身份与实际 staging 内容，只带对应锁、脚本、图标、文档和二进制。分别生成并本地验证 .sha256，解压到干净目录试运行。按修订后的流程一次上传两个 tar.gz，校验文件留本地。任一区未过门禁则暂停双包发布，不混入旧包或移动已有 tag。
- README 增加选区、升级、安装、语言和浏览器回跳说明及英文入口。`docs/building.md` 给出每区同步、构建、校验和打包命令，`docs/architecture.md` 说明身份、锁和回调边界，故障排查覆盖协议关联、过期登录、字体和区域诊断。行为落地后再更新这些用户文档。
- **发布门禁** 两区都用真实资源执行 `npm test`、`cargo fmt --check`、`cargo clippy --locked --all-targets`、`cargo test --locked`（Cargo 均指定 `--manifest-path src-tauri/Cargo.toml`），另跑各区 contract:check、补丁准备、release 构建、打包校验与桌面冒烟。保留 CN 单独构建能力，方便在 GLOBAL 受阻时维护 CN。

## 需要维护者决定的产品行为

1. 是否要求两区同时在线。上述方案默认并排安装、一次运行一个区。
2. 是否接受 CN 资产改名，以及两区上游错峰时是否允许单区独立发布。建议先采用显式区名和同版双包。
3. GLOBAL 未注册协议处理器时，是否提供用户级单独注册入口。建议允许只注册浏览器回调，无需为此修改 input 组。
