#!/bin/sh
# Renders the app icon for every platform from render-icon.py (Blender 5 on PATH).
set -eu
HERE=$(cd "$(dirname "$0")" && pwd); APPLE=$HERE/..; RES=$APPLE/../android/app/src/main/res
render() { blender -b --python-exit-code 1 -P "$HERE/render-icon.py" -- "$@" >/dev/null; }
render "$APPLE/AppIcon.icon/Assets/Icon.png" 1024 512 frame=1.0 grey="$APPLE/AppIcon-Dev.icon/Assets/Icon.png"
render "$RES/drawable-nodpi/ic_launcher_background.png" 432 512 frame=0.6667
