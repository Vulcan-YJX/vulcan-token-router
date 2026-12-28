#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

usage() {
  cat <<'USAGE'
用法：bash scripts/package.sh [--target TARGET] [--offline] [--deb | --no-deb] [--deb-config FILE]
默认打包当前平台；支持 Linux、Windows、macOS 的 x86_64 / aarch64。
--target 传给 Cargo，用于同平台多架构或已配置交叉工具链的环境。
在 Ubuntu 上打包 GNU/Linux 目标时同时生成 .deb；默认配置 scripts/deb.control。
产物写入 dist/，包含桌面程序和计价 JSON 示例；不含本地配置或密钥。
USAGE
}
target="$(rustc -vV | sed -n 's/^host: //p')"
flags=()
deb=auto
deb_config=scripts/deb.control
while (( $# )); do
  case "$1" in
    --target) [[ $# -ge 2 ]] || { usage >&2; exit 2; }; target="$2"; shift ;;
    --offline) flags+=(--offline) ;;
    --deb) deb=yes ;;
    --no-deb) deb=no ;;
    --deb-config) [[ $# -ge 2 ]] || { usage >&2; exit 2; }; deb_config="$2"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
  shift
done
name=vulcan-token-router
version="$(sed -nE 's/^version = "([^"]+)"$/\1/p' Cargo.toml | head -n 1)"
case "$target" in
  x86_64-pc-windows-msvc|aarch64-pc-windows-msvc|x86_64-pc-windows-gnu) binary="$name.exe"; archive=zip;;
  x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu|x86_64-unknown-linux-musl|aarch64-unknown-linux-musl|x86_64-apple-darwin|aarch64-apple-darwin) binary="$name"; archive=tar.gz;;
  *) printf '不支持的目标：%s\n' "$target" >&2; exit 2;;
esac
if [[ "$deb" == auto ]]; then
  deb=no
  if [[ "$target" == *-unknown-linux-gnu ]] && grep -qx 'ID=ubuntu' /etc/os-release 2>/dev/null; then
    deb=yes
  fi
fi
if [[ "$deb" == yes ]]; then
  case "$target" in
    x86_64-unknown-linux-gnu) deb_arch=amd64 ;;
    aarch64-unknown-linux-gnu) deb_arch=arm64 ;;
    *) echo '.deb 打包仅适用于 GNU/Linux 的 x86_64 或 aarch64 目标' >&2; exit 2 ;;
  esac
  for tool in dpkg dpkg-deb readelf; do
    command -v "$tool" >/dev/null || { echo ".deb 打包缺少 $tool（Ubuntu 安装 dpkg 和 binutils）" >&2; exit 1; }
  done
  [[ -r "$deb_config" ]] || { echo "无法读取 .deb 配置：$deb_config" >&2; exit 1; }
fi
if ! rustup target list --installed | grep -Fx "$target" >/dev/null; then
  if (( ${#flags[@]} )); then printf '请先安装 Rust target: %s\n' "$target" >&2; exit 1; fi
  rustup target add "$target"
fi
if [[ "$archive" == zip ]]; then
  if ! command -v zip >/dev/null && ! command -v powershell.exe >/dev/null; then echo '需要 zip 或 powershell.exe' >&2; exit 1; fi
fi
# macOS ships Bash 3.2, which treats an empty array as unset under nounset.
cargo build --release --locked --target "$target" ${flags[@]+"${flags[@]}"}
base="$name-v$version-$target"
mkdir -p "dist/$base"
artifact="${CARGO_TARGET_DIR:-target}/$target/release/$binary"
files=(README.md pricing.example.json OFL-VulcanCJK.txt)
cp README.md examples/pricing.example.json assets/OFL-VulcanCJK.txt "dist/$base/"
case "$target" in
  *-apple-darwin)
    app='Vulcan Token Router.app'
    contents="dist/$base/$app/Contents"
    mkdir -p "$contents/MacOS" "$contents/Resources" "$contents/Helpers"
    cp -f "$artifact" "$contents/MacOS/$binary"
    cp -f "$artifact" "$contents/Helpers/$name-service"
    cp assets/OFL-VulcanCJK.txt assets/vulcan.icns "$contents/Resources/"
    sed "s/@VERSION@/$version/g" scripts/macos.Info.plist > "$contents/Info.plist"
    # Seal the full app bundle rather than relying on the linker's executable-only signature.
    if [[ "$(uname -s)" == Darwin ]]; then
      /usr/bin/codesign --force --sign - "$contents/Helpers/$name-service"
      /usr/bin/codesign --force --sign - "dist/$base/$app"
    fi
    files+=("$app")
    ;;
  *) cp -f "$artifact" "dist/$base/"; files+=("$binary") ;;
esac
archive_entries=()
for file in "${files[@]}"; do archive_entries+=("$base/$file"); done
if [[ "$archive" == tar.gz ]]; then
  # Keep macOS-specific AppleDouble metadata out of the portable archive.
  COPYFILE_DISABLE=1 tar -czf "dist/$base.tar.gz" -C dist "${archive_entries[@]}"
elif command -v zip >/dev/null; then
  (cd dist && zip -q -FS "$base.zip" "${archive_entries[@]}")
else
  # Compress-Archive receives the exact portable bundle contents, not unrelated files in dist/.
  (cd "dist/$base" && powershell.exe -NoProfile -NonInteractive -Command "Compress-Archive -LiteralPath '$binary','README.md','pricing.example.json','OFL-VulcanCJK.txt' -DestinationPath '../$base.zip' -Force")
fi
printf '已打包：dist/%s.%s\n' "$base" "$archive"

if [[ "$target" == *-apple-darwin && "$(uname -s)" == Darwin ]]; then
  stage="$(mktemp -d "dist/.dmg-stage.XXXXXX")"
  trap 'rm -rf -- "$stage"' EXIT
  mkdir "$stage/image"
  /usr/bin/ditto "dist/$base/$app" "$stage/image/$app"
  ln -s /Applications "$stage/image/Applications"
  /usr/bin/hdiutil create -volname "Vulcan Token Router" -srcfolder "$stage/image" -format UDZO "$stage/package.dmg"
  mv -f "$stage/package.dmg" "dist/$base.dmg"
  printf '已打包：dist/%s.dmg\n' "$base"
fi

if [[ "$deb" == yes ]]; then
  glibc="$(readelf --version-info --wide "$artifact" | sed -nE 's/^.*Name: GLIBC_([0-9]+(\.[0-9]+)+) +Flags:.*$/\1/p' | sort -V | tail -n 1)"
  [[ -n "$glibc" ]] || { echo '无法确定二进制需要的 GLIBC 版本' >&2; exit 1; }
  stage="$(mktemp -d "dist/.deb-stage.XXXXXX")"
  trap 'rm -rf -- "$stage"' EXIT
  mkdir -m 0755 "$stage/root"
  build_root="$stage/root"
  mkdir -p "$build_root/DEBIAN"
  sed -e "s/@VERSION@/$version/g" -e "s/@ARCH@/$deb_arch/g" -e "s/@GLIBC@/$glibc/g" "$deb_config" > "$build_root/DEBIAN/control"
  pkg_name="$(sed -n 's/^Package: *//p' "$build_root/DEBIAN/control")"
  pkg_version="$(sed -n 's/^Version: *//p' "$build_root/DEBIAN/control")"
  pkg_arch="$(sed -n 's/^Architecture: *//p' "$build_root/DEBIAN/control")"
  [[ "$pkg_name" =~ ^[a-z0-9][a-z0-9.+-]+$ ]] || { echo '无效的 Debian Package 字段' >&2; exit 1; }
  dpkg --validate-version "$pkg_version"
  [[ "$pkg_arch" == "$deb_arch" ]] || { echo "Debian Architecture 必须与目标一致（$deb_arch）" >&2; exit 1; }
  install -Dm755 "$artifact" "$build_root/usr/bin/$name"
  install -Dm644 scripts/vulcan-token-router.desktop "$build_root/usr/share/applications/$name.desktop"
  install -Dm644 assets/vulcan.png "$build_root/usr/share/icons/hicolor/128x128/apps/$name.png"
  install -Dm644 README.md "$build_root/usr/share/doc/$pkg_name/README.md"
  install -Dm644 examples/pricing.example.json "$build_root/usr/share/doc/$pkg_name/pricing.example.json"
  install -Dm644 assets/OFL-VulcanCJK.txt "$build_root/usr/share/doc/$pkg_name/OFL-VulcanCJK.txt"
  sed -i "/^Installed-Size:/d" "$build_root/DEBIAN/control"
  size="$(du -sk "$build_root/usr" | cut -f1)"
  # Prepend the calculated field so it works with or without a trailing blank line.
  sed -i "1iInstalled-Size: $size" "$build_root/DEBIAN/control"
  deb_file="dist/${pkg_name}_${pkg_version#*:}_${deb_arch}.deb"
  dpkg-deb --root-owner-group --build "$build_root" "$stage/package.deb"
  mv -f -- "$stage/package.deb" "$deb_file"
  printf '已打包：%s\n' "$deb_file"
fi
