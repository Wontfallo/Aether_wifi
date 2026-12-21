#!/bin/sh
set -eu
cd "$HOME/dev/Aether_doctor"
if [ ! -r /dev/dri/renderD128 ]; then
  export LIBGL_ALWAYS_SOFTWARE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1 WEBKIT_DISABLE_COMPOSITING_MODE=1
fi
exec /usr/bin/python3 ./doctor.py "$@"
