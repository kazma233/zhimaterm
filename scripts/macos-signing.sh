#!/usr/bin/env bash
# macOS 开发签名：优先使用签名身份（本机已有证书直接签；默认身份不存在时
# 在独立开发钥匙串里自动创建自签名证书，使本地网络/TCC 授权跨重编保留）。
# 用法: macos-signing.sh <identity> <app-id> <app-path>
# identity 为空时退回 ad-hoc 签名。
set -euo pipefail

identity="${1:-}"
app_id="${2:?missing app id}"
app="${3:?missing app path}"
pass="zhimabox-dev"
keychain="$HOME/Library/Keychains/${app_id}-dev.keychain-db"
tmp=""
search_list_changed=0
orig_keychains=()

cleanup() {
  if [ "$search_list_changed" = 1 ]; then
    if [ "${#orig_keychains[@]}" -gt 0 ]; then
      security list-keychains -d user -s "${orig_keychains[@]}" >/dev/null
    else
      security list-keychains -d user -s >/dev/null
    fi
  fi
  if [ -n "$tmp" ]; then
    rm -rf "$tmp"
  fi
}
trap cleanup EXIT

has_identity() {
  security find-identity -p codesigning "$@" 2>/dev/null | grep -Fq "\"$identity\""
}

create_dev_identity() {
  mkdir -p "$HOME/Library/Keychains"
  if [ ! -f "$keychain" ]; then
    security create-keychain -p "$pass" "$keychain" >/dev/null
    security unlock-keychain -p "$pass" "$keychain"
    security set-keychain-settings "$keychain" >/dev/null
  fi
  tmp="$(mktemp -d)"
  /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -sha256 -days 3650 \
    -keyout "$tmp/key.pem" -out "$tmp/cert.pem" \
    -subj "/CN=$identity" \
    -addext "basicConstraints=critical,CA:FALSE" \
    -addext "keyUsage=critical,digitalSignature" \
    -addext "extendedKeyUsage=critical,codeSigning" >/dev/null 2>&1
  /usr/bin/openssl pkcs12 -export -inkey "$tmp/key.pem" -in "$tmp/cert.pem" \
    -out "$tmp/identity.p12" -passout "pass:$pass"
  security import "$tmp/identity.p12" -k "$keychain" -P "$pass" \
    -T /usr/bin/codesign -T /usr/bin/security >/dev/null
  # 允许 codesign 非交互访问私钥，否则会弹钥匙串授权框
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$pass" "$keychain" >/dev/null
  echo "created dev signing identity '$identity' in $keychain" >&2
}

sign_with_dev_keychain() {
  if codesign --force --keychain "$keychain" --sign "$identity" "$app" 2>/dev/null; then
    return 0
  fi
  # 旧版 macOS 上 codesign --keychain 不按 CN 在指定钥匙串里解析身份，需临时把
  # 开发钥匙串加入搜索列表重试；只在这段修改，退出时还原。
  while IFS= read -r line; do
    orig_keychains+=("$line")
  done < <(security list-keychains -d user | sed -E 's/^[[:space:]]*"//; s/"[[:space:]]*$//')
  search_list_changed=1
  if [ "${#orig_keychains[@]}" -gt 0 ]; then
    security list-keychains -d user -s "$keychain" "${orig_keychains[@]}" >/dev/null
  else
    security list-keychains -d user -s "$keychain" >/dev/null
  fi
  codesign --force --keychain "$keychain" --sign "$identity" "$app"
}

if [ -z "$identity" ]; then
  codesign --force --sign - "$app"
  exit 0
fi

if [ -f "$keychain" ]; then
  security unlock-keychain -p "$pass" "$keychain" >/dev/null
  security set-keychain-settings "$keychain" >/dev/null
fi

if has_identity "$keychain"; then
  sign_with_dev_keychain
elif has_identity; then
  codesign --force --sign "$identity" "$app"
else
  create_dev_identity
  sign_with_dev_keychain
fi
