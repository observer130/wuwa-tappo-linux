# 故障排查

## 区域与功能限制

CN 和 GLOBAL 可以分别安装，一次只能运行一个。切换前请从托盘退出当前实例。两区都启用自启动时只有先获得锁的实例能启动，建议只为常用区域开启自启动。

GLOBAL 的浏览器回调已用合成数据离线验证。实际浏览器回跳、角色选择、UID 发码与登录、会话续期、退出和断网恢复仍需账号验证。国服账号历史仅限 CN。两区的网络诊断分别使用本区配置。

### GLOBAL 浏览器登录没有回到应用

- 先退出 CN，在同一桌面会话中打开 GLOBAL。运行 `xdg-mime query default x-scheme-handler/wuwa-buddy` 应得到 `wuwa-tappo-global-auth.desktop`。若关联到其他应用，请先在系统设置中核对默认处理器。安装脚本不会强制更改默认项。
- 解压版需要 `xdg-utils` 和 `desktop-file-utils`。在包目录以桌面用户执行 `./install.sh --register-callback`，移除时执行 `./install.sh --unregister-callback`。完整卸载菜单也会移除指向本目录的入口。源码目录下请在选项前加 `--region global`。deb 自带系统级入口，用户级同名文件会优先。
- 移动安装目录、替换二进制或从解压版改用 deb 时，先退出旧实例并移除旧的用户级关联。转交要求两个进程属于同一用户且运行同一可执行文件，依赖可访问的 `/proc` 和私有运行目录。
- 在应用中重新发起登录并在 15 分钟内完成，只使用最新页面。只有 code 的回调无法完成官方登录。托盘隐藏时仍能接收回调，可按 F9 恢复窗口。桌面分派时 URL 可能短暂出现在进程参数中，请勿分享回调链接、命令行截图或浏览器记录。

### GLOBAL 语言与字体

官方界面支持英语、繁体中文、日语、韩语、法语、德语、西班牙语、葡萄牙语和泰语。已保存的选择优先于语言 Cookie 和浏览器语言。仅有简体中文时使用英语。缺字时可检查系统 CJK 和泰语字体，安装对应的 Noto 字体后重新启动。

日志位于 `$XDG_DATA_HOME/dev.w33d.wuwatappo.<region>.linux/logs/app.log`，默认数据根目录为 `~/.local/share`。把 `<region>` 替换为 `cn` 或 `global`。下面用 CN 的默认路径查看日志。

```bash
tail -n 200 ~/.local/share/dev.w33d.wuwatappo.cn.linux/logs/app.log
```

也可以在官方设置/关于页使用“打开日志目录”。

日志由后台线程通过有界队列写入，突发大量消息时低优先级（trace/debug/info）条目可能被丢弃，warn/error 有独立预留并有丢弃计数；正常退出会 flush/drain 队列，进程被强制终止时队列末尾可能来不及落盘。

单条日志超过 128 KiB 时只记录 `[oversized log message omitted]`，不会保留可能含敏感信息的原文片段。

## 重置或启动中断

清除缓存后若未能自动重启，请退出并重新启动。恢复完成前，该环境暂停保存计数。若终端提示 `Could not recover local data`，请检查应用数据目录的权限、剩余空间和计数文件是否完整。修复后重新启动，程序会再次尝试恢复；不要直接删除计数文件，其中包含重置前的归档。

若出现 `input_worker_initialization_timeout`，说明输入监听未在 3 秒内就绪。请检查 X11 会话和输入设备是否响应，再重新开启监听。该错误不代表缺少 input 组权限。

## 主窗口空白或完全透明

请优先通过 `run.sh` 启动。它会设置：

```bash
GDK_BACKEND=x11
WEBKIT_FORCE_COMPOSITING_MODE=1
```

二进制启动时也会在未显式设置的情况下补齐这两个变量；若你手动覆盖了 `GDK_BACKEND` / `WEBKIT_FORCE_COMPOSITING_MODE`，请确认值正确。缺少 `WEBKIT_FORCE_COMPOSITING_MODE=1` 时，WebKitGTK 的透明合成层可能只显示空白。确认：

```bash
GDK_BACKEND=x11 WEBKIT_FORCE_COMPOSITING_MODE=1 ./run.sh
```

如果仍然空白，尝试关闭其他合成器特效或切换 X11 会话，并提供 `app.log` 与显卡/驱动信息。

## 菜单、按钮和拖动都没反应

先按一次 `F7`。官方“游戏模式”会禁用与桌宠的交互，而且这个开关会持久化；日志中 `[SETTINGS] ... game_mode=true` 表示它正在生效。再按 `F7` 或重新打开设置关闭游戏模式即可恢复。

如果 `F7` 没有反应，先确认快捷键没有被改掉（设置页可查看），再检查 `[INPUT] granted=true running=true` 与 `[HIT]` 日志。快捷键由原生层从 `evdev` 匹配，输入监听未启动时不会生效。

## 键盘/点击计数不动

桌宠需要读取 `/dev/input/event*`：

```bash
id -nG "$USER"            # 应包含 input
ls -l /dev/input/event*   # 通常 root:input，权限 660
```

修复：

```bash
sudo usermod -aG input "$USER"
# 当前会话立即生效：
newgrp input
./run.sh
```

手柄按键也依赖同一权限。若使用 Flatpak/Snap 或容器运行，`input` 组与 `/dev/input` 可能不可见，请改用发行版原生包。

## 手柄按键不计入点击

官方前端会把 `gamepad-button-press` 计入点击。Linux 后端直接从 `/dev/input/event*` 读取手柄按键与方向键，同样需要 `input` 组权限；确认：

```bash
ls -l /dev/input/by-id/ | grep -i -E 'joystick|gamepad'
id -nG "$USER"            # 应包含 input
```

若手柄被 Steam Input 映射成键盘/鼠标，系统可能不再暴露原始手柄事件；关闭 Steam Input 或改用原生模式后再试。蓝牙手柄重新连接后，后端最多 2 秒内会自动重新扫描设备。

## 提示“无法读取键鼠监听状态”/“监听尚未启动”

- 确认 `webkit2gtk-4.1` 运行库存在：`ldd bin/wuwatappo-linux | grep webkit`。
- 确认没有其他实例占用锁：`run.sh` 使用 `$XDG_RUNTIME_DIR/wuwa-tappo-linux.lock`，二进制自身使用同目录下的 `wuwa-tappo-linux.instance.lock`；没有 `XDG_RUNTIME_DIR` 时文件名会带上当前 uid（`/tmp/wuwa-tappo-linux-<uid>*.lock`）。
- 查看日志中 `[INPUT]` 行的 `granted` / `running` / `error`。

## 分数缩放下列表/按钮点不中或窗口偏移

先看日志：

```bash
grep '\[WEBVIEW\]' ~/.local/share/dev.w33d.wuwatappo.cn.linux/logs/app.log | tail
```

应显示 `devicePixelRatio=1.25/1.5/2.0`，且随后有：

```bash
grep '\[HIT\]' ~/.local/share/dev.w33d.wuwatappo.cn.linux/logs/app.log | tail
```

`[HIT] regions=N` 表示官方前端已上报命中区域；`[HIT] first non-empty regions: ...` 会给出 CSS 像素矩形。若 `devicePixelRatio` 与实际不符，或命中区域一直为 0，请附上这些日志提交 Issue。

如果只有某个显示器混合缩放时偏移，尝试把主窗口切到该显示器后重新打开面板；跨显示器不同缩放仍是已知限制。

点击桌宠时还可以检查原生鼠标事件：

```bash
grep '\[MOUSE\]' ~/.local/share/dev.w33d.wuwatappo.cn.linux/logs/app.log | tail -20
```

`[MOUSE]` 逐次坐标日志在 release 构建中默认关闭，避免在输入热点路径上格式化日志；发布包中看不到这一类行是预期行为。排查点击命中时请使用 debug 构建，或以同一构建流程开启 debug 日志后再复现。

- `target=true`：事件会送到官方前端。
- `aux=true` / `target=false`：光标被判定在关于/面板等辅助窗口上，主窗口不应处理这次点击。若位置明显不对，请附上该行日志。

主窗口的鼠标穿透由 XShape 输入区域实现。日志中的 `[SHAPE] mode=regions rects=N` 表示输入区域已更新；如果该行为 `rects=0` 且没有更新，桌宠区域不会接收点击。`[SHAPE] force_ignore=true (regions kept)` 表示官方前端的临时整窗穿透记账（启动、拖拽结束）；它不清空输入区域，`rects=0` 只会来自游戏模式或前端上报的空区域。

## Wayland 下悬停与点击行为

Wayland 只把指针事件交给有输入区域的 XWayland 窗口，指针离开桌宠的输入区域后，X11 全局坐标会冻结在离开位置。移植版因此用主窗口的 GDK enter/leave 通知维护 `pointer_inside`：离开区域时原生层发送一次 `mouse-leave` 事件，冻结采样不再驱动悬停，官方自动隐藏计时可正常下陷；指针停在原地而命中区域重新盖回时（拖拽结束、宠物自行移动），日志会出现 `[POINTER] re-entered hit region without motion` 并恢复悬停。该自动恢复还需要「采样曾被当时的命中区域判为不覆盖」的见证；见证按 evdev 运动纪元打标，物理移动会作废旧见证，因此过渡区域在 leave 通知到达前完成也能计入。前提是物理离开后命中区域在无运动期间保持不动，若前端恰好在此时调整区域，可能误恢复一次悬停。区域外点击仍计入计数，但伴随的 `mouse-move` 是窗外哨兵坐标（CSS 约 -100000），官方前端缓存的指针位置会被钉到窗外，因此不会命中桌宠、宝箱或触发拖动；`mouse-leave` 只由离开区域的 crossing 通知发送。

拖拽结束后窗口保持可交互：官方前端的 force ignore 状态在原生层只记账、不清空输入区域。此时指针静止点击宠物区域会被本应用消费而不是落透到桌面，与 Windows 有别，但官方前端对两种来源的响应一致；全屏游戏/视频等窗口与桌宠重叠时，该区域同样由本应用窗口消费，这是保留输入区域换取交互可恢复的代价。

桌宠光标由前端命令与样式表共同提供：`set_native_input_cursor` 的 kind 由原生层递归设置到整棵窗口树（含 WebKit 子窗口），同时镜像进样式表属性 `--wuwa-pet-cursor`，`.pet-dock` 子树按该属性解析光标，两个写入者因此同值、移动时不会闪烁。拖拽启用时桌宠上是手形，勾选「禁用移动」后是普通箭头（与官方前端判定一致），宝箱按钮上是手形结点。若桌宠上始终是箭头而非手形，多为当前光标主题缺少 `grab`（原生会按 `closed-hand`、`hand2` 别名回退），或前端资源未经过本轮样式补丁（重新 `npm run prepare:frontend` 构建）；若移动时光标仍来回切换，请附带 app.log 与桌面环境信息反馈。

chest-only 模式（游戏模式中宝箱就绪）把主窗口输入区域收窄到宝箱按钮时，悬停不会触发宝箱倒计时（Windows 原生可以），这是平台的已知降级。需要悬停显示计时请关闭游戏模式；chest-only 模式下桌宠本体不在输入区域内，把指针移回桌宠上不会恢复悬停。

## Wayland 下无法点击、焦点异常或位置偏移

支持路径是 **X11 / XWayland**。请：

1. 确认 `run.sh` 设置了 `GDK_BACKEND=x11`。
2. 在 GNOME/KDE 的 Wayland 会话中允许 XWayland。
3. 若面板窗口被显示器边缘裁切，可拖动标题栏；这属于窗口定位限制。

纯 Wayland 原生后端尚未实现，欢迎提交适配 PR。

## 拔插显示器或改分辨率后窗口位置不对

官方 Windows 版由原生层监听显示变化并向面板窗口广播 `cat-display-switched`，前端收到后重新排布。Linux 移植没有等价的显示变化监听，因此：

- 拔插显示器、切换分辨率或合并/拆分显示器后，已经打开的 面板/登录/关于/更新 窗口不会自动重新居中或重排；关闭后重新打开即可（打开时会按主窗所在显示器居中）。
- 官方 `sync_main_window_to_current_monitor` 在移植版里只把主窗设为「所有工作区可见」，不会把窗口搬到另一台显示器，主窗停留在原位置。需要换屏幕时直接把桌宠拖过去（拖动移动的就是原生窗口）。

## 登录框没有最近账号下拉

历史下拉是移植层补充能力，依赖官方登录表单的固定锚点（账号框 `anchor-account`、手机号框 `anchor-phone`）和 SDK 的 `onLoginSuccessful` 事件；官方前端升级后若输入框 id 或渲染时机变化，脚本会静默降级为没有下拉，登录本身不受影响。排查顺序：

1. 确认 `npm run prepare:frontend` 由当前源码产出，且构建日志中没有 `prepare-frontend` 失败。
2. 用调试构建打开登录窗口，确认表单渲染后仍存在 `anchor-account` 与 `anchor-phone` 两个 id。
3. 历史保存在应用数据目录 `localstorage/` 的同源 LocalStorage 键 `wuwatappo-login-accounts` / `wuwatappo-login-phones`；删除这两个键可以清空下拉内容。
4. 只有 SDK 确认成功的登录才会写入，被拒绝的尝试不会出现在下拉里。

## 面板/登录/联机一直加载

这些功能依赖官方服务与登录态：

- 未登录时部分面板会保持加载态，先完成国服账号登录。
- 登录态依赖 `patchCookieStorage`。如果登录成功但后续请求返回 `10002`，确认构建来自当前源码且 `prepare:frontend` 成功；WebKitGTK 不向 `tauri://` 来源暴露 JavaScript Cookie，缺少该补丁会丢掉 `infoToken`。
- 冷启动时 `user/me` 的 `network_error` 最多尝试 3 次（重试间隔 1s、2s），不会因网络尚未就绪直接显示未登录。如果日志仍出现 `[AUTH] event=boot logged_in=false`，可查看界面是否提示 `10003`：这表示服务端已判定 token 失效（常见于在其他设备登录后旧 token 被顶掉），需要重新登录，客户端无法恢复。
- 账号服务是单会话策略：同一账号在新设备登录会生成新 token，旧 token 在下一次请求时返回 `10003`。多设备同时在线不是 Linux 移植层的设置，客户端无法绕过。
- 登录态保存在应用数据目录的 `localstorage/` 中，可用“彻底重置”重新登录；不要把该目录或 token 发给他人。
- 检查系统时间是否准确，TLS 与签名校验对时间敏感。
- 官方维护期间会显示维护提示；此时“退出”会关闭整个应用。
- 联机需要能访问所安装区域的官方 API 主机，具体地址见下表。

## 联机时报 WebSocket 错误

原生代理仅接受本区 API 主机的 WSS 443 和 `/socket.io/` 路径。网络诊断使用同区 HTTPS 来源。

| 区域 | API 主机 | 资源主机 | 诊断指针 |
| --- | --- | --- | --- |
| CN | `api-mc-wuwatappo.kurogames-global.com` | `mc-wuwatappo.kurogames-global.com` | `latest_host.json` |
| GLOBAL | `api-wutheringwaves-wuwatappo.kurogames-global.com` | `wutheringwaves-wuwatappo.kurogames-global.com` | `latest-global_host.json` |

原生诊断的 `complete` 仅表示请求探测的主机可通过 TCP 443 连接。WebSocket 还会校验调用窗口为 `main`、`panel` 或 `login`。公司代理、透明代理或 DNS 劫持可能改变证书/主机名，导致握手失败。查看日志中的 `WebSocket handshake rejected` 或 `TLS` 信息。

## 断网/恢复后离线提示更新不及时

官方前端把两路输入合成为网络状态：Windows 原生在系统网络变化时发出的 `cat-native-network-status-changed`，以及前端自己的健康检查。Linux 移植不做系统级网络监听，也不发这个原生事件（Windows 专属能力，已显式降级），网络状态完全由前端判定：它请求官方 API 的 `/api/common/activity-config`（3 秒超时，失败后按 2s、4s、8s、15s、30s 重试），并监听浏览器的 `online` / `offline` 事件。

因此拔网线、切换 Wi-Fi 或恢复网络后，离线横幅与重试节奏最多要等到下一次健康检查或浏览器事件才更新，不会有原生通道的即时通知。重连逻辑本身不受影响；如果长时间停在离线状态，先看日志里的 `NETWORK` 健康检查结果。

## 启动时提示已在运行

如果系统托盘可用，主窗口或任务栏的关闭操作会隐藏到托盘，退出请使用托盘菜单的“退出”。如果托盘不可用，关闭窗口会直接退出应用。如果你用 `F9` 隐藏了桌宠，进程会继续运行，再按一次 `F9` 即可恢复；窗口被隐藏到托盘时，`F9` 也会恢复窗口。请先检查两区进程及共享锁的持有者。

```bash
pgrep -af '(^|/)wuwatappo(-global)?-linux( |$)'
RUNTIME="${XDG_RUNTIME_DIR:-/tmp}"
SUFFIX=""
[[ -n "${XDG_RUNTIME_DIR:-}" ]] || SUFFIX="-$(id -u)"
fuser -v "$RUNTIME/wuwa-tappo-linux$SUFFIX.lock"
fuser -v "$RUNTIME/wuwa-tappo-linux$SUFFIX.instance.lock"
```

不要在实例仍在运行时删除锁文件，否则可能启动第二个实例。`run.sh` 持有启动器锁；二进制自身还会持有进程级实例锁，因此直接运行 `bin/wuwatappo-linux` 也会被拦截。两把锁都由内核在进程退出时释放，锁 fd 不会继承给 WebKit 子进程。

## 托盘图标不显示

托盘依赖 `libayatana-appindicator3`（或 `libappindicator3`）。确认：

```bash
ldconfig -p | grep -E 'ayatana-appindicator|libappindicator3'
```

若缺失，安装 `libayatana-appindicator3-1`（Debian/Ubuntu）或 `libappindicator-gtk3`（Arch/Fedora）后重启应用。GNOME 需要 AppIndicator/KStatusNotifierItem 扩展；KDE、XFCE、Cinnamon 等通常自带支持。托盘不可用时应用会自动禁用“关闭到托盘”，关闭主窗口会直接退出。

Linux 托盘后端（libappindicator）不向应用上报图标点击事件，因此左键点击托盘图标不会唤回主窗口，只有右键菜单生效：菜单里的背包/图鉴/合成/联机/设置项会在弹出对应面板前先显示主窗口。隐藏到托盘后也可以按 F9 唤回。

## 预编译包报 `GLIBC_2.39 not found`

发布包在 Ubuntu 24.04 构建。Ubuntu 22.04、Debian 12 等旧系统请从源码构建（见 [building.md](building.md)），或使用更新的发行版。

## 应用内更新提示从不出现

官方安装版靠 NSIS 安装器完成更新与卸载（`get_installer_launch_mode`、`inspect_install_directory`、`is_installed_app_running`、`get_silent_nsis_status`、`start_silent_nsis_install`、`get_silent_nsis_uninstall_status`、`start_silent_nsis_uninstall`、`launch_installed_app`、`exit_installed_app` 等命令）。Linux 包由 `npm run package` 产生，没有 NSIS 等价步骤，这些命令也没有原生实现；`check_app_update` 固定返回 `null`，前端因此不会提示更新，更新窗口只在维护公告时出现。

升级方式是下载新版 tar.gz 覆盖安装（见 [README](../README.md) 的安装步骤），本地配置与点击计数保存在应用数据目录，覆盖不会丢失。

## 彻底重置

以下示例仅针对 CN 的默认数据路径。GLOBAL 的目录名为 `dev.w33d.wuwatappo.global.linux`。先退出应用并核对区域与数据根目录。

```bash
pkill -f wuwatappo-linux || true
rm -rf ~/.local/share/dev.w33d.wuwatappo.cn.linux
```

这会删除登录态、点击计数和日志。桌面菜单项可用 `./install.sh --uninstall` 移除。设置页的“清除全部本地缓存”也会在重启后清理 WebKit 数据；若清理被中断，下次启动会继续完成。

## 提交 Issue 时请附上

- 发行版与版本、`echo $XDG_SESSION_TYPE`、桌面环境、X11/XWayland。
- `app.log` 中相关片段（**先确认没有账号、Cookie、token 等敏感信息**）。
- 复现步骤与是否使用发布包/自编译。
