#!/bin/sh
set -eu
cd "$(dirname "$0")"
cargo build --release --offline --locked
# Keep the staging app out of Spotlight so only the installed copy appears.
app=target/package.noindex/ClipBridge.app
dest="$app/Contents"
icons=target/ClipBridge.iconset
mkdir -p dist "$dest/MacOS" "$dest/Resources" "$icons"
cp target/release/clipbridge "$dest/MacOS/ClipBridge"
cp assets/Info.plist "$dest/Info.plist"
for size in 16 32 128 256 512; do
  rsvg-convert -w "$size" assets/ClipBridge.svg -o "$icons/icon_${size}x${size}.png"
  rsvg-convert -w "$((size*2))" assets/ClipBridge.svg -o "$icons/icon_${size}x${size}@2x.png"
done
magick "$icons/icon_256x256.png" -define icon:auto-resize=256,128,64,48,32,24,16 dist/ClipBridge.ico
iconutil -c icns "$icons" -o "$dest/Resources/ClipBridge.icns"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
