# Wuwa Tappo for Linux

[English](README.md) | 简体中文

在 Linux 桌面运行《鸣潮》桌宠 Wuwa Tappo。这是一个非官方的社区移植项目，使用 Rust、Tauri 2 和 WebKitGTK 运行内嵌的官方界面。支持 **x86_64 Linux 上的 X11 和 XWayland**，无需安装 Windows 虚拟机或 Wine。

[下载发布包](https://github.com/observer130/wuwa-tappo-linux/releases) · [构建指南](docs/building.md) · [故障排查](docs/troubleshooting.md)

## 安装与运行

先安装 WebKitGTK 4.1、GTK 3 等[运行依赖](docs/building.md#runtime-dependencies)。然后根据**游戏账号所属的服务器**选择下载包。

| 账号 | 发布包 | 应用菜单 |
| --- | --- | --- |
| 国服（CN） | `wuwa-tappo-linux-cn-<version>-x86_64.tar.gz` | Wuwa Tappo CN Linux |
| 国际服（GLOBAL） | `wuwa-tappo-linux-global-<version>-x86_64.tar.gz` | Wuwa Tappo GLOBAL Linux |

将下载的压缩包解压到准备长期使用的目录。在解压后的文件夹中打开终端，以当前用户依次运行以下命令。

```bash
./install.sh
./run.sh
```

安装脚本会创建应用菜单入口，并按需调用 `sudo` 将用户加入 `input` 组。该权限允许读取输入设备，包括其他应用中的按键。首次加入该组后，建议注销并重新登录 Linux，让新权限对所有启动方式生效。之后可以从应用菜单启动，也可以运行 `./run.sh`。

*国服和国际服的应用不可同时运行，如果需要切换，请先退出当前启动的应用。*

### 登录与语言

- **国服** — 打开设置，选择通行证登录或游戏 UID 登录。
- **国际服** — 在应用中选择浏览器登录，按浏览器提示打开 Wuwa Tappo。应用会在打开浏览器前刷新 `wuwa-buddy` 处理器。如果浏览器仍没有唤起应用，可在解压目录运行 `./install.sh --register-callback`，或检查[回调设置](docs/troubleshooting.md#the-browser-does-not-return-to-global)。

如果另一台设备登录，桌宠可能进入休眠状态，需要点击桌宠上的**激活**按钮恢复本设备。登录流程和设置页都可以打开登录设备列表，用于查看或退出设备；详见[设备处理](docs/troubleshooting.md#login-device-list-and-sleeping-session)。

国际服支持英语、繁体中文、日语、韩语、法语、德语、西班牙语、葡萄牙语和泰语。

使用国际服浏览器登录或联机前，请阅读[验证范围和已知限制](docs/troubleshooting.md#global-verification)。

### 桌面操作

| 默认快捷键 | 操作 |
| --- | --- |
| F7 | 切换游戏模式，暂停或恢复桌宠交互 |
| F8 | 切换显示器 |
| F9 | 隐藏或显示桌宠，也可从托盘唤回 |

右键点击桌宠或托盘图标，可打开设置、调整桌宠大小和透明度。托盘可用时，关闭主窗口只会隐藏桌宠。要完全退出，请在托盘菜单中选择“退出”。没有可用托盘时，关闭主窗口即可退出。

### 升级与卸载

#### 应用内更新

**升级时无需先卸载旧版。** 同一服务区的登录状态、设置和点击计数保存在用户数据目录中，新版会自动沿用。

1. 联网后等待自动更新提示，或打开**设置**，点击**检查更新**。
2. 查看版本号和更新说明，确认后应用会从 GitHub 下载对应服务区的最新正式版，校验签名和 SHA-256，自动解压、原地替换并重启。无需关闭开机自启动，也不用重新运行 `install.sh`。
3. 重启后检查设置和点击计数。确认正常后，可删除安装目录旁的隐藏备份文件夹 `.wuwa-backup-*`。若启动失败，请参阅[更新故障与恢复](docs/troubleshooting.md#upgrades-and-resets)。

#### 卸载

**卸载时**，先关闭开机自启动并退出应用，在当前安装目录运行 `./install.sh --uninstall`，然后删除解压后的文件夹。

卸载脚本会移除应用菜单项、图标和指向该目录的国际服登录回调。个人数据会保留，用户也不会被移出 `input` 组。

## 从源码构建

安装[构建依赖](docs/building.md#build-dependencies)后，在仓库根目录执行以下命令。将 `region` 设为 `cn` 或 `global`。

```bash
region=global
npm ci
npm run assets:sync -- --region "$region"
npm run build -- --region "$region"
./run.sh --region "$region"
```

构建过程会校验锁定的安装包，静态提取并嵌入资源，全程不会运行 Windows 安装程序。原生桥接实现见[架构说明](docs/architecture.md)，反馈问题前请阅读[提交指南](docs/troubleshooting.md#report-a-problem)。

## 隐私与许可

登录和在线功能使用官方服务。移植层仅在本地记录脱敏日志，不增加遥测。请勿分享个人数据目录、登录回调链接或令牌。

本项目的原创代码采用 [MIT 许可](LICENSE)。官方名称、美术、音频、字体及其他资源归 KURO GAMES、Irox Games 及相应权利人所有，仍受各自条款约束，不适用本项目的 MIT 许可，请勿将官方资源用于商业再分发。

官方下载入口 · [国服](https://download-mc-wuwatappo.kurogames-global.com/download/) · [国际服](https://download-wutheringwaves-wuwatappo.kurogames-global.com/download/en/)
