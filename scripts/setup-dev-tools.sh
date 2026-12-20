#!/usr/bin/env bash
# herdr-app 開發環境一鍵安裝腳本
# 安裝：Rust (1.95.0) + Zig (0.16.0) + Bun (1.4.4) + just + uv（UI sandbox 輸入用）
# 特性：預設不使用管理員權限，全部裝到 $HOME 下，冪等設計可重複執行；
#       另可透過 --system / --system-only 在 Linux 安裝 apt 系統與無頭顯示依賴（weston / xwayland / xvfb / imagemagick）
#
# 用法：
#   chmod +x scripts/setup-dev-tools.sh
#   ./scripts/setup-dev-tools.sh
#   # 連同 Linux apt 系統與 UI sandbox 依賴一起安裝（需 root 或 sudo）：
#   ./scripts/setup-dev-tools.sh --system
#   # 僅安裝 Linux apt 系統與 UI sandbox 依賴（適合在容器外層以 docker exec -u root 執行）：
#   ./scripts/setup-dev-tools.sh --system-only
#   # 或指定版本：
#   RUST_TOOLCHAIN=1.95.0 ZIG_VERSION=0.16.0 BUN_VERSION=1.4.4 JUST_VERSION=1.60.0 ./scripts/setup-dev-tools.sh
#
# 安裝完成後需確保 PATH 包含：
#   export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$HOME/.bun/bin:$PATH"
#
# 對應 CI 設定：.github/workflows/ci.yml env.RUST_TOOLCHAIN / env.ZIG_VERSION
# 對應 justfile：just build / just test / just check (bun + cargo + zig)
# 對應 sandbox：scripts/sandbox (weston + xwayland + imagemagick + uv)

set -euo pipefail

# ── 可覆寫版本（與 CI 鎖定） ──────────────────────────────────────────────
RUST_TOOLCHAIN="${RUST_TOOLCHAIN:-1.95.0}"
ZIG_VERSION="${ZIG_VERSION:-0.16.0}"
BUN_VERSION="${BUN_VERSION:-1.4.4}"
JUST_VERSION="${JUST_VERSION:-1.60.0}"
UV_VERSION="${UV_VERSION:-}"
INSTALL_SYSTEM_DEPS="${INSTALL_SYSTEM_DEPS:-0}"
SYSTEM_ONLY="${SYSTEM_ONLY:-0}"

for arg in "$@"; do
  case "$arg" in
    --system)      INSTALL_SYSTEM_DEPS=1 ;;
    --system-only) INSTALL_SYSTEM_DEPS=1; SYSTEM_ONLY=1 ;;
    -h|--help)
      sed -n '2,23p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "未知參數：$arg（請用 --help 查看用法）" >&2
      exit 2
      ;;
  esac
done

# ── 路徑 ──────────────────────────────────────────────────────────────────
CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
BUN_INSTALL="${BUN_INSTALL:-$HOME/.bun}"
LOCAL_BIN="$HOME/.local/bin"
LOCAL_OPT="$HOME/.local/opt"

# ── 顏色 ──────────────────────────────────────────────────────────────────
if [[ -t 1 ]]; then
  GREEN='\033[0;32m'; YELLOW='\033[1;33m'; RED='\033[0;31m'; DIM='\033[2m'; RESET='\033[0m'
else
  GREEN=''; YELLOW=''; RED=''; DIM=''; RESET=''
fi
info()  { echo -e "${GREEN}[info]${RESET} $*"; }
warn()  { echo -e "${YELLOW}[warn]${RESET} $*"; }
err()   { echo -e "${RED}[error]${RESET} $*" >&2; }
step()  { echo -e "\n${GREEN}==>${RESET} $*"; }

# ── 系統偵測 ───────────────────────────────────────────────────────────────
OS="$(uname -s)"
ARCH="$(uname -m)"
case "$OS" in
  Linux)  OS_ID="linux" ;;
  Darwin) OS_ID="macos" ;;
  *)      OS_ID="linux" ;; # 預設當 linux 處理
esac
case "$ARCH" in
  x86_64|amd64) ARCH_ID="x86_64" ;;
  aarch64|arm64) ARCH_ID="aarch64" ;;
  *) warn "未知架構 $ARCH，嘗試以 $ARCH 直接作為檔名"; ARCH_ID="$ARCH" ;;
esac

info "系統：$OS ($OS_ID) / $ARCH ($ARCH_ID)"
info "目標版本：rust=$RUST_TOOLCHAIN  zig=$ZIG_VERSION  bun=$BUN_VERSION  just=$JUST_VERSION"
info "安裝路徑：CARGO_HOME=$CARGO_HOME  BUN_INSTALL=$BUN_INSTALL  LOCAL_BIN=$LOCAL_BIN"

mkdir -p "$CARGO_HOME/bin" "$LOCAL_BIN" "$LOCAL_OPT" "$BUN_INSTALL/bin" 2>/dev/null || true

# 確保本次執行可用
export PATH="$CARGO_HOME/bin:$LOCAL_BIN:$BUN_INSTALL/bin:$PATH"

# ── 前置檢查 ──────────────────────────────────────────────────────────────
need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    err "缺少必要工具：$1，請先安裝後再執行本腳本"
    return 1
  fi
}
# curl / tar / xz / unzip 為安裝過程所需，大多系統已內建
for cmd in curl tar; do
  need_cmd "$cmd" || true
done
if ! command -v curl >/dev/null 2>&1 && ! command -v wget >/dev/null 2>&1; then
  err "需要 curl 或 wget 來下載檔案"
  exit 1
fi

fetch() {
  # 用法：fetch <url> <output_file>
  local url="$1" out="$2"
  if command -v curl >/dev/null 2>&1; then
    curl --proto '=https' --tlsv1.2 -fL --retry 3 --retry-delay 2 -o "$out" "$url"
  else
    wget -qO "$out" "$url"
  fi
}

# ── 1) Rust / rustup ─────────────────────────────────────────────────────
install_rust() {
  step "1/5 Rust $RUST_TOOLCHAIN"

  # 已安裝且版本相符則跳過
  if command -v rustc >/dev/null 2>&1; then
    local cur
    cur="$(rustc --version 2>/dev/null | awk '{print $2}')" || cur=""
    if [[ "$cur" == "$RUST_TOOLCHAIN" ]]; then
      info "rustc $cur 已符合需求，跳過"
      return 0
    else
      info "目前 rustc $cur，與需求 $RUST_TOOLCHAIN 不同，將安裝/切換"
    fi
  fi

  if ! command -v rustup >/dev/null 2>&1; then
    info "安裝 rustup..."
    local tmp
    tmp="$(mktemp -t rustup-init.XXXXXX.sh)"
    trap 'rm -f "$tmp"' RETURN
    fetch "https://sh.rustup.rs" "$tmp"
    chmod +x "$tmp"
    # --no-modify-path：不改 .bashrc，由本腳本與使用者自行管理 PATH
    "$tmp" -y --default-toolchain "$RUST_TOOLCHAIN" --profile minimal --no-modify-path
    # shellcheck disable=SC1091
    [[ -f "$CARGO_HOME/env" ]] && source "$CARGO_HOME/env" || true
    export PATH="$CARGO_HOME/bin:$PATH"
  fi

  # 確保有指定工具鏈
  if command -v rustup >/dev/null 2>&1; then
    info "rustup 安裝工具鏈 $RUST_TOOLCHAIN..."
    rustup toolchain install "$RUST_TOOLCHAIN" --profile minimal --no-self-update || rustup toolchain install "$RUST_TOOLCHAIN" --profile minimal
    rustup default "$RUST_TOOLCHAIN" || true
  fi

  # 驗證
  if command -v rustc >/dev/null 2>&1; then
    info "rustc $(rustc --version)  cargo $(cargo --version)"
  else
    err "rustc 安裝後仍找不到，請檢查 PATH 是否包含 $CARGO_HOME/bin"
    return 1
  fi
  trap - RETURN 2>/dev/null || true
}

# ── 2) Zig ────────────────────────────────────────────────────────────────
install_zig() {
  step "2/5 Zig $ZIG_VERSION"

  if command -v zig >/dev/null 2>&1; then
    local cur
    cur="$(zig version 2>/dev/null | tr -d '[:space:]')" || cur=""
    if [[ "$cur" == "$ZIG_VERSION" ]]; then
      info "zig $cur 已符合需求，跳過"
      return 0
    else
      info "目前 zig $cur，與需求 $ZIG_VERSION 不同，將重新安裝"
    fi
  fi

  # 官方命名：zig-{arch}-{os}-{version}.tar.xz
  # 例如：zig-x86_64-linux-0.16.0.tar.xz / zig-aarch64-macos-0.16.0.tar.xz
  # 參見 https://ziglang.org/download/index.json
  local zig_os
  case "$OS_ID" in
    linux) zig_os="linux" ;;
    macos) zig_os="macos" ;;
    *)     zig_os="linux" ;;
  esac
  local zig_arch
  case "$ARCH_ID" in
    x86_64)  zig_arch="x86_64" ;;
    aarch64) zig_arch="aarch64" ;;
    *)       zig_arch="$ARCH_ID" ;;
  esac

  local tarball="zig-${zig_arch}-${zig_os}-${ZIG_VERSION}.tar.xz"
  local url="https://ziglang.org/download/${ZIG_VERSION}/${tarball}"
  local dest_dir="$LOCAL_OPT/zig-${ZIG_VERSION}"
  local tmpfile
  tmpfile="$(mktemp -t zig.XXXXXX.tar.xz)"

  info "下載 $url ..."
  if ! fetch "$url" "$tmpfile"; then
    err "下載失敗：$url"
    err "請檢查版本是否存在：https://ziglang.org/download/index.json"
    rm -f "$tmpfile"
    return 1
  fi

  info "解壓到 $dest_dir ..."
  rm -rf "$dest_dir"
  mkdir -p "$LOCAL_OPT"

  # 嘗試系統 tar + xz；若無 xz，改用 Python lzma 解壓（避免依賴 xz-utils）
  extract_ok=0
  if tar -tf "$tmpfile" >/dev/null 2>&1; then
    if tar -xJf "$tmpfile" -C "$LOCAL_OPT" 2>/dev/null; then
      extract_ok=1
    fi
  fi
  if [[ $extract_ok -ne 1 ]]; then
    info "系統 tar/xz 不可用，改用 Python 解壓（無需 xz 指令）..."
    if command -v python3 >/dev/null 2>&1; then
      python3 - "$tmpfile" "$LOCAL_OPT" <<'PY'
import lzma, tarfile, sys, pathlib
src = pathlib.Path(sys.argv[1])
dst = pathlib.Path(sys.argv[2])
# 先以 lzma 解 xz，再以 tar 解包
with lzma.open(src, 'rb') as xz:
    with tarfile.open(fileobj=xz, mode='r') as tf:
        tf.extractall(dst)
PY
      if [[ $? -eq 0 ]]; then
        extract_ok=1
      fi
    fi
  fi
  if [[ $extract_ok -ne 1 ]]; then
    err "無法解壓 $tarball（tar 與 Python 皆失敗），請確認 tar / python3 可用"
    rm -f "$tmpfile"
    return 1
  fi
  rm -f "$tmpfile"

  # 解壓後目錄名即為 zig-{arch}-{os}-{ver}
  local extracted="$LOCAL_OPT/zig-${zig_arch}-${zig_os}-${ZIG_VERSION}"
  if [[ ! -d "$extracted" ]]; then
    # 相容：有些舊版解壓後名稱略有不同，用萬用字元搜尋
    extracted="$(find "$LOCAL_OPT" -maxdepth 1 -type d -name "zig-*-${ZIG_VERSION}" | head -n1)"
  fi
  if [[ -z "$extracted" || ! -f "$extracted/zig" ]]; then
    err "解壓後找不到 zig 執行檔"
    return 1
  fi

  # 建立 symlink 到 LOCAL_BIN 與 CARGO_HOME/bin，兩處都放以確保 PATH 命中
  mkdir -p "$LOCAL_BIN" "$CARGO_HOME/bin"
  ln -sf "$extracted/zig" "$LOCAL_BIN/zig"
  ln -sf "$extracted/zig" "$CARGO_HOME/bin/zig"
  # 清理舊版 symlink（若曾用不同路徑）
  [[ -L "$HOME/.local/zig" ]] && rm -f "$HOME/.local/zig" || true

  if command -v zig >/dev/null 2>&1; then
    info "zig $(zig version)  -> $extracted/zig"
  else
    # PATH 未含 LOCAL_BIN 時直接用完整路徑驗證
    "$extracted/zig" version && info "zig 已安裝於 $extracted/zig，請將 $LOCAL_BIN 加入 PATH"
  fi
}

# ── 3) Bun ────────────────────────────────────────────────────────────────
install_bun() {
  step "3/5 Bun $BUN_VERSION"

  if command -v bun >/dev/null 2>&1; then
    local cur
    cur="$(bun --version 2>/dev/null | tr -d '[:space:]')" || cur=""
    # bun --version 僅回傳數字如 1.4.4
    if [[ "$cur" == "$BUN_VERSION" ]]; then
      info "bun $cur 已符合需求，跳過"
      return 0
    else
      info "目前 bun $cur，與需求 $BUN_VERSION 不同，將重新安裝"
    fi
  fi

  info "安裝 bun $BUN_VERSION 到 $BUN_INSTALL ..."
  mkdir -p "$BUN_INSTALL"
  export BUN_INSTALL
  local tmp
  tmp="$(mktemp -t bun-install.XXXXXX.sh)"
  trap 'rm -f "$tmp"' RETURN
  fetch "https://bun.sh/install" "$tmp"
  bash "$tmp" "bun-v${BUN_VERSION}"
  trap - RETURN 2>/dev/null || true

  # 確保 symlink 在 LOCAL_BIN
  if [[ -f "$BUN_INSTALL/bin/bun" ]]; then
    mkdir -p "$LOCAL_BIN"
    ln -sf "$BUN_INSTALL/bin/bun" "$LOCAL_BIN/bun" 2>/dev/null || true
    if [[ -f "$BUN_INSTALL/bin/bunx" ]]; then
      ln -sf "$BUN_INSTALL/bin/bunx" "$LOCAL_BIN/bunx" 2>/dev/null || true
    fi
  fi

  export PATH="$BUN_INSTALL/bin:$LOCAL_BIN:$PATH"
  if command -v bun >/dev/null 2>&1; then
    info "bun $(bun --version)  -> $(command -v bun)"
  else
    err "bun 安裝後仍找不到，請檢查 PATH 是否包含 $BUN_INSTALL/bin"
    return 1
  fi
}

# ── 4) just ──────────────────────────────────────────────────────────────
install_just() {
  step "4/5 just $JUST_VERSION"

  if command -v just >/dev/null 2>&1; then
    local cur
    # just --version 輸出如 "just 1.60.0"
    cur="$(just --version 2>/dev/null | awk '{print $2}')" || cur=""
    if [[ "$cur" == "$JUST_VERSION" ]]; then
      info "just $cur 已符合需求，跳過"
      return 0
    else
      info "目前 just $cur，與需求 $JUST_VERSION 不同，將重新安裝"
    fi
  fi

  # 優先用官方預編譯 musl 二進位（快，無需編譯）
  # 命名規則：just-{ver}-{target}.tar.gz
  # linux:  x86_64-unknown-linux-musl / aarch64-unknown-linux-musl
  # macos:  x86_64-apple-darwin / aarch64-apple-darwin
  local target=""
  case "${OS_ID}-${ARCH_ID}" in
    linux-x86_64)  target="x86_64-unknown-linux-musl" ;;
    linux-aarch64) target="aarch64-unknown-linux-musl" ;;
    macos-x86_64)   target="x86_64-apple-darwin" ;;
    macos-aarch64)  target="aarch64-apple-darwin" ;;
    *) warn "未知 target ${OS_ID}-${ARCH_ID}，改用 cargo 安裝"; target="" ;;
  esac

  if [[ -n "$target" ]]; then
    local tarball="just-${JUST_VERSION}-${target}.tar.gz"
    local url="https://github.com/casey/just/releases/download/${JUST_VERSION}/${tarball}"
    local tmpfile
    tmpfile="$(mktemp -t just.XXXXXX.tar.gz)"
    info "下載 $url ..."
    if fetch "$url" "$tmpfile"; then
      local tmpdir
      tmpdir="$(mktemp -d -t just.XXXXXX)"
      trap 'rm -rf "$tmpfile" "$tmpdir"' RETURN
      tar -xzf "$tmpfile" -C "$tmpdir"
      # 解壓內容為 just 二進位（與 README 等）
      if [[ -f "$tmpdir/just" ]]; then
        mkdir -p "$LOCAL_BIN" "$CARGO_HOME/bin"
        install -m 755 "$tmpdir/just" "$LOCAL_BIN/just"
        # 同時放到 cargo bin 以相容既有 PATH
        cp -f "$LOCAL_BIN/just" "$CARGO_HOME/bin/just" 2>/dev/null || true
        rm -rf "$tmpfile" "$tmpdir"
        trap - RETURN 2>/dev/null || true
        info "just $(just --version)  -> $(command -v just)"
        return 0
      else
        warn "解壓後未找到 just 二進位，改用 cargo 安裝"
      fi
      rm -rf "$tmpfile" "$tmpdir" 2>/dev/null || true
      trap - RETURN 2>/dev/null || true
    else
      warn "下載 just 二進位失敗，改用 cargo 安裝"
      rm -f "$tmpfile" 2>/dev/null || true
    fi
  fi

  # 備援：cargo install
  if ! command -v cargo >/dev/null 2>&1; then
    err "無法安裝 just：cargo 不可用且預編譯下載失敗"
    err "請先確保 Rust 安裝成功，或手動下載：https://github.com/casey/just/releases/tag/${JUST_VERSION}"
    return 1
  fi
  info "以 cargo 安裝 just $JUST_VERSION（需編譯，較慢）..."
  cargo install just --locked --version "$JUST_VERSION"
  if command -v just >/dev/null 2>&1; then
    info "just $(just --version)"
  fi
}

# ── 5) uv（scripts/sandbox 模擬滑鼠鍵盤輸入用）────────────────────────────
install_uv() {
  step "5/5 uv${UV_VERSION:+ $UV_VERSION}"

  if command -v uv >/dev/null 2>&1; then
    local cur
    cur="$(uv --version 2>/dev/null | awk '{print $2}')" || cur=""
    if [[ -z "$UV_VERSION" || "$cur" == "$UV_VERSION" ]]; then
      info "uv ${cur:-已安裝} 已符合需求，跳過"
      return 0
    else
      info "目前 uv $cur，與需求 $UV_VERSION 不同，將重新安裝"
    fi
  fi

  local url="https://astral.sh/uv/install.sh"
  if [[ -n "$UV_VERSION" ]]; then
    url="https://astral.sh/uv/${UV_VERSION}/install.sh"
  fi

  info "安裝 uv 到 $LOCAL_BIN ..."
  local tmp
  tmp="$(mktemp -t uv-install.XXXXXX.sh)"
  trap 'rm -f "$tmp"' RETURN
  fetch "$url" "$tmp"
  UV_NO_MODIFY_PATH=1 UV_UNMANAGED_INSTALL="$LOCAL_BIN" sh "$tmp"
  trap - RETURN 2>/dev/null || true

  if command -v uv >/dev/null 2>&1; then
    info "uv $(uv --version)  -> $(command -v uv)"
  else
    err "uv 安裝後仍找不到，請檢查 PATH 是否包含 $LOCAL_BIN"
    return 1
  fi
}

# ── Linux 系統與 UI sandbox 依賴（需 root 或 sudo）────────────────────────
LINUX_BUILD_DEPS=(
  pkg-config clang libclang-dev
  libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev
  libvulkan-dev mesa-vulkan-drivers libfontconfig-dev libfreetype-dev
)
LINUX_UI_DEPS=(
  weston xwayland xvfb imagemagick
)

install_linux_system_deps() {
  if [[ "$OS_ID" != "linux" ]]; then
    warn "--system / --system-only 僅適用於 Linux，略過 apt 安裝"
    return 0
  fi
  if ! command -v apt-get >/dev/null 2>&1; then
    err "找不到 apt-get，請手動安裝：${LINUX_BUILD_DEPS[*]} ${LINUX_UI_DEPS[*]}"
    return 1
  fi

  step "安裝 Linux 系統建置與 UI sandbox 依賴（apt）"
  local prefix=()
  if [[ "${EUID:-$(id -u)}" -ne 0 ]]; then
    if command -v sudo >/dev/null 2>&1; then
      prefix=(sudo)
    else
      err "目前為非 root（uid=$(id -u)）且系統未安裝 sudo，無法執行 apt-get。"
      err "請於容器外層執行："
      err "  docker exec -u root <container> bash $(realpath "$0" 2>/dev/null || echo scripts/setup-dev-tools.sh) --system-only"
      return 1
    fi
  fi

  DEBIAN_FRONTEND=noninteractive "${prefix[@]}" apt-get update
  DEBIAN_FRONTEND=noninteractive "${prefix[@]}" apt-get install -y --no-install-recommends \
    "${LINUX_BUILD_DEPS[@]}" "${LINUX_UI_DEPS[@]}"
}

# ── 執行 ──────────────────────────────────────────────────────────────────
main() {
  if [[ "$INSTALL_SYSTEM_DEPS" -eq 1 ]]; then
    install_linux_system_deps
  fi

  if [[ "$SYSTEM_ONLY" -eq 1 ]]; then
    info "系統依賴安裝完成（--system-only 已略過使用者工具鏈）。"
    if [[ "$OS_ID" == "linux" ]]; then
      echo "  headless 容器執行 weston / scripts/sandbox 前，請確認 XDG_RUNTIME_DIR 已建立："
      echo "    export XDG_RUNTIME_DIR=/tmp/xdg-\$UID && mkdir -p -m 700 \"\$XDG_RUNTIME_DIR\""
    fi
    return 0
  fi

  install_rust
  install_zig
  install_bun
  install_just
  install_uv

  step "驗證安裝"
  echo "  rustc: $(rustc --version 2>&1 || echo '未安裝')"
  echo "  cargo: $(cargo --version 2>&1 || echo '未安裝')"
  echo "  zig:   $(zig version 2>&1 || echo '未安裝')"
  echo "  bun:   $(bun --version 2>&1 || echo '未安裝')"
  echo "  just:  $(just --version 2>&1 || echo '未安裝')"
  echo "  uv:    $(uv --version 2>&1 || echo '未安裝')"

  echo ""
  info "安裝完成！請確保 PATH 包含以下路徑（加入 ~/.bashrc 或 ~/.zshrc）："
  echo "  export PATH=\"\$HOME/.cargo/bin:\$HOME/.local/bin:\$HOME/.bun/bin:\$PATH\""
  echo ""
  echo "  然後執行："
  echo "    source \"\$HOME/.cargo/env\" 2>/dev/null || export PATH=\"\$HOME/.cargo/bin:\$HOME/.local/bin:\$HOME/.bun/bin:\$PATH\""
  echo "    just --list          # 查看可用 recipe"
  echo "    just build           # cargo build --locked"
  echo "    just test            # bun + cargo test（Linux 需系統依賴，見下）"
  echo "    scripts/sandbox up   # 啟動無頭 Weston + Xwayland UI 測試沙盒"
  echo ""
  if [[ "$OS_ID" == "linux" ]]; then
    if [[ "$INSTALL_SYSTEM_DEPS" -ne 1 ]]; then
      echo -e "${DIM}Linux 額外系統依賴（需管理員權限，可用 --system / --system-only 安裝）：${RESET}"
      echo "  建置與測試（.github/workflows/ci.yml）+ UI sandbox / herdr-app check（weston / xwayland / xvfb / imagemagick）："
      echo "    apt-get update && apt-get install -y --no-install-recommends \\"
      echo "      ${LINUX_BUILD_DEPS[*]} \\"
      echo "      ${LINUX_UI_DEPS[*]}"
      echo ""
      echo -e "${DIM}  若容器內沒有 sudo，可從宿主機執行：${RESET}"
      echo "    docker exec -u root <container> bash scripts/setup-dev-tools.sh --system-only"
      echo ""
    fi
    echo -e "${DIM}Headless 容器執行 scripts/sandbox / weston 注意事項：${RESET}"
    echo "    export XDG_RUNTIME_DIR=/tmp/xdg-\$UID && mkdir -p -m 700 \"\$XDG_RUNTIME_DIR\""
    echo "    # 單獨執行 herdr-app check 時可用 xvfb-run -a target/debug/herdr-app check <mod>"
  fi
  if [[ "$OS_ID" == "macos" ]]; then
    echo -e "${DIM}macOS 建議：${RESET} xcode-select --install  及  brew install pkg-config"
  fi
}

main "$@"
