# Linux / termux toolchain. Source it from fish:
#   source scripts/env.fish
# Machine paths are at the top; on termux chroot the Flutter SDK is ~/flutter and
# the Android SDK sits under ~/android-sdk instead of /opt.

set -gx PF_HOME /opt
set -gx PF_NDK /opt/android-ndk

set -l pf_here (dirname (status --current-filename))
set -gx PIPEFADER_REPO (path resolve $pf_here/..)
set -gx ANDROID_HOME $PF_HOME/android-sdk
set -gx ANDROID_SDK_ROOT $ANDROID_HOME
set -gx ANDROID_NDK_HOME $PF_NDK
set -gx ANDROID_NDK_ROOT $PF_NDK
set -gx PUB_CACHE $PIPEFADER_REPO/.cache/pub
set -gx XDG_CONFIG_HOME $PIPEFADER_REPO/.cache/xdg-config
set -gx XDG_CACHE_HOME $PIPEFADER_REPO/.cache/xdg-cache
set -gx FLUTTER_SUPPRESS_ANALYTICS true

# `/opt/flutter` is owned by another user, so git calls against it need the
# exception. Setting it here keeps every command from carrying the prefix.
set -gx GIT_CONFIG_COUNT 1
set -gx GIT_CONFIG_KEY_0 safe.directory
set -gx GIT_CONFIG_VALUE_0 $PF_HOME/flutter

fish_add_path --global $PF_HOME/flutter/bin
