#!/bin/sh
set -eu
cd "$(dirname "$0")"
tools="${HARMONY_TOOLCHAIN_DIR:-$HOME/Library/Huawei/command-line-tools}"
export DEVECO_SDK_HOME="${DEVECO_SDK_HOME:-$tools/sdk}"
"$tools/bin/ohpm" install --all
exec "$tools/bin/hvigorw" assembleHap --mode module -p module=entry@default -p product=default -p buildMode=debug --no-daemon
