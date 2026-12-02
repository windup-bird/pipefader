# POSIX version of scripts/env.fish, for bash/sh sessions (termux chroot, CI).
#   . scripts/env.sh
# Machine paths are at the top; on termux chroot set PF_HOME to your home and
# PF_NDK to the NDK you unpacked there.

PF_HOME=${PF_HOME:-/opt}
PF_NDK=${PF_NDK:-/opt/android-ndk}
PF_FLUTTER_OWNER=${PF_FLUTTER_OWNER:-$PF_HOME/flutter}

PF_HERE=$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)
PIPEFADER_REPO=$(cd "$PF_HERE/.." && pwd)
export PIPEFADER_REPO

export ANDROID_HOME="$PF_HOME/android-sdk"
export ANDROID_SDK_ROOT="$ANDROID_HOME"
export ANDROID_NDK_HOME="$PF_NDK"
export ANDROID_NDK_ROOT="$PF_NDK"
export PUB_CACHE="$PIPEFADER_REPO/.cache/pub"
export XDG_CONFIG_HOME="$PIPEFADER_REPO/.cache/xdg-config"
export XDG_CACHE_HOME="$PIPEFADER_REPO/.cache/xdg-cache"
export FLUTTER_SUPPRESS_ANALYTICS=true

# `/opt/flutter` is owned by another user, so git calls against it need the
# exception. Setting it here keeps every command from carrying the prefix.
export GIT_CONFIG_COUNT=1
export GIT_CONFIG_KEY_0=safe.directory
export GIT_CONFIG_VALUE_0="$PF_FLUTTER_OWNER"

case ":$PATH:" in
  *":$PF_HOME/flutter/bin:"*) ;;
  *) PATH="$PF_HOME/flutter/bin:$PATH" ;;
esac
export PATH
