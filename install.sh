#!/usr/bin/env bash
# Register Wuwa Tappo in the desktop menu and grant read access to input devices.
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# The package step fixes this value. A source checkout can select either build.
REGION=source
LAUNCH_ARGS=""
if [[ "$REGION" == source ]]; then
  REGION=cn
  if [[ "${1:-}" == --region ]]; then REGION="${2:?missing region}"; shift 2; fi
  LAUNCH_ARGS=" --region $REGION"
fi
case "$REGION" in
  cn) EXE=wuwatappo-linux; TARGET=src-tauri/target; APP_ID=wuwa-tappo-linux ;;
  global) EXE=wuwatappo-global-linux; TARGET=src-tauri/target/global; APP_ID=wuwa-tappo-global-linux ;;
  *) echo "Invalid region" >&2; exit 1 ;;
esac

USER_NAME="${SUDO_USER:-$USER}"
# `sudo ./install.sh` resets HOME to /root; keep the desktop entry in the real
# user's home so it shows up in their menu.
USER_HOME="$(getent passwd "$USER_NAME" | cut -d: -f6 || true)"
USER_HOME="${USER_HOME:-$HOME}"
ACTION="${1:-}"
if (( $# > 1 )) || [[ -n "$ACTION" && "$ACTION" != --uninstall &&
  !( "$REGION" == global && ( "$ACTION" == --register-callback || "$ACTION" == --unregister-callback ) ) ]]; then
  echo "Unexpected installer arguments" >&2; exit 1
fi
BIN="$DIR/bin/$EXE"
if [[ -x "$DIR/$TARGET/release/$EXE" ]]; then BIN="$DIR/$TARGET/release/$EXE"; fi
AUTH_DIR="${XDG_DATA_HOME:-$USER_HOME/.local/share}/applications"
AUTH_ID=wuwa-tappo-global-auth.desktop
AUTH_FILE="$AUTH_DIR/$AUTH_ID"
MIME=x-scheme-handler/wuwa-buddy

callback_entry() {
  if [[ -n "${SUDO_USER:-}" || "$HOME" != "$USER_HOME" ]]; then
    echo "Run ./install.sh$LAUNCH_ARGS --register-callback or --unregister-callback as your desktop user." >&2
    return 1
  fi
  if [[ "$ACTION" == --uninstall || "$ACTION" == --unregister-callback ]]; then
    if [[ -f "$AUTH_FILE" ]] && grep -Fxq "Exec=\"$BIN\" --auth-callback %u" "$AUTH_FILE"; then
      rm -f -- "$AUTH_FILE"
      update-desktop-database "$AUTH_DIR" || return 1
    fi
    return 0
  fi
  local handler tmp
  if ! command -v update-desktop-database >/dev/null || ! command -v xdg-mime >/dev/null; then
    echo "Install desktop-file-utils and xdg-utils for GLOBAL browser login." >&2
    return 1
  fi
  handler="$(xdg-mime query default "$MIME" 2>/dev/null || true)"
  if [[ -n "$handler" && "$handler" != "$AUTH_ID" ]]; then
    echo "Another application handles wuwa-buddy. Check your desktop defaults first." >&2
    return 1
  fi
  case "$BIN" in
    *[[:cntrl:]]*|*'%'*|*'"'*|*'$'*|*'`'*|*'\'*) echo "Unsupported desktop entry path." >&2; return 1 ;;
  esac
  mkdir -p "$AUTH_DIR" || return 1
  tmp="$(mktemp "$AUTH_DIR/.wuwa-auth.XXXXXXXX")" || return 1
  cat > "$tmp" <<DESKTOP || return 1
[Desktop Entry]
Type=Application
Name=Wuwa Tappo GLOBAL Login
Exec="$BIN" --auth-callback %u
MimeType=$MIME;
Terminal=false
NoDisplay=true
DESKTOP
  mv -fT -- "$tmp" "$AUTH_FILE" || return 1
  update-desktop-database "$AUTH_DIR" || return 1
  if [[ "$(xdg-mime query default "$MIME" 2>/dev/null || true)" != "$AUTH_ID" ]]; then
    echo "Select Wuwa Tappo GLOBAL Login for wuwa-buddy in desktop settings." >&2
    return 1
  fi
}
if [[ "$ACTION" == --unregister-callback ]]; then callback_entry; exit 0; fi
DESKTOP_FILE="$USER_HOME/.local/share/applications/$APP_ID.desktop"
ICON_DIR="$USER_HOME/.local/share/icons/hicolor/256x256/apps"
ICON_FILE="$ICON_DIR/$APP_ID.png"

if [[ "${1:-}" == "--uninstall" ]]; then
  if [[ "$REGION" == global ]]; then callback_entry || true; fi
  rm -f "$DESKTOP_FILE" "$ICON_FILE"
  update-desktop-database "$USER_HOME/.local/share/applications" >/dev/null 2>&1 || true
  echo "已移除桌面菜单项。应用数据（登录状态、点击计数、日志）仍在用户目录中，可手动删除。"
  exit 0
fi

if [[ ! -x "$DIR/run.sh" || ! -x "$DIR/bin/$EXE" ]] \
  && [[ ! -x "$DIR/$TARGET/release/$EXE" ]]; then
  echo "未找到可执行文件。请先下载发布包，或运行 'npm run build -- --region $REGION' 构建。" >&2
  exit 1
fi
if [[ "$ACTION" == --register-callback ]]; then callback_entry; exit 0; fi
if [[ "$REGION" == global ]]; then callback_entry || echo "GLOBAL browser callback setup incomplete." >&2; fi
chmod +x "$DIR/run.sh" "$DIR/bin/$EXE" 2>/dev/null || true

if ! getent group input >/dev/null 2>&1; then
  echo "[..] 创建 input 组"
  sudo groupadd --system input
fi

if getent group input | awk -F: '{print $4}' | tr ',' '\n' | grep -qx "$USER_NAME"; then
  echo "[ok] $USER_NAME 已在 input 组中"
else
  echo "[..] 将 $USER_NAME 加入 input 组（读取全局键盘/鼠标需要）"
  sudo usermod -aG input "$USER_NAME"
  echo "[ok] 已加入；当前会话可直接用 ./run.sh 启动，重新登录后所有启动方式生效"
fi

mkdir -p "$USER_HOME/.local/share/applications" "$ICON_DIR"
SOURCE_ICON=""
ICONS="$DIR/src-tauri/icons"
if [[ "$REGION" == global ]]; then ICONS="$DIR/build/global/icons"; fi
for candidate in "$DIR/assets/icon.png" "$ICONS/128x128.png"; do
  if [[ -f "$candidate" ]]; then SOURCE_ICON="$candidate"; break; fi
done
ICON_LINE=""
if [[ -n "$SOURCE_ICON" ]]; then
  cp "$SOURCE_ICON" "$ICON_FILE"
  ICON_LINE="Icon=$ICON_FILE"
fi

cat > "$DESKTOP_FILE" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Wuwa Tappo ${REGION^^} Linux
Comment=Unofficial Linux port of the Wuwa Tappo ${REGION^^} desktop pet
Exec="$DIR/run.sh"$LAUNCH_ARGS
Path=$DIR
$ICON_LINE
Terminal=false
Categories=Utility;
Keywords=wuwa;wuthering waves;desktop pet;
StartupWMClass=$EXE
DESKTOP
chmod +x "$DESKTOP_FILE"
update-desktop-database "$USER_HOME/.local/share/applications" >/dev/null 2>&1 || true

echo
echo "安装完成。启动："
echo "  $DIR/run.sh$LAUNCH_ARGS"
echo "或在应用菜单中搜索 “Wuwa Tappo ${REGION^^} Linux”。"
echo "卸载菜单项：$DIR/install.sh$LAUNCH_ARGS --uninstall"
