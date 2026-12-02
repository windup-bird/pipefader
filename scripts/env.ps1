# Windows toolchain for the Rust bridge (desktop DLL and Android arm64).
#   . .\scripts\env.ps1
# Machine-specific paths live at the top; change them on another box. The scripts
# live in the repo instead of a user profile so a fresh shell is one line.

$git = 'C:\Users\windupbird\Git'
$repo = Split-Path -Parent $PSScriptRoot
$ndk = "$git\android-sdk\ndk\28.2.13676358"
$sysroot = "$ndk\toolchains\llvm\prebuilt\windows-x86_64\sysroot"
$openssl = 'C:\Program Files\OpenSSL-Win64'
$llvm = 'C:\Program Files\LLVM\bin'

$env:PIPEFADER_REPO = $repo
$env:JAVA_HOME = "$git\jdk"
$env:ANDROID_HOME = "$git\android-sdk"
$env:ANDROID_SDK_ROOT = $env:ANDROID_HOME
$env:ANDROID_NDK_HOME = $ndk
$env:ANDROID_NDK_ROOT = $ndk
$env:GRADLE_USER_HOME = "$repo\.cache\gradle"
$env:PUB_CACHE = "$repo\.cache\pub"
$env:FLUTTER_STORAGE_BASE_URL = 'https://storage.flutter-io.cn'
$env:PUB_HOSTED_URL = 'https://pub.flutter-io.cn'
$env:FLUTTER_SUPPRESS_ANALYTICS = 'true'
# GitHub is not reliably reachable from here, and the Flutter tool's version
# check runs `git fetch` against it; CI mode makes it skip that.
$env:CI = 'true'
$env:LIBCLANG_PATH = $llvm

# rusqlite's bundled SQLCipher needs OpenSSL headers and a library file. The
# Shining Light install keeps the MSVC builds under lib\VC\x64; `openssl-lib`
# holds libcrypto_static.lib renamed to libcrypto.lib, so bridge.dll links the
# crypto in and the app folder needs no libcrypto-4-x64.dll beside it.
$env:OPENSSL_DIR = $openssl
$env:OPENSSL_LIB_DIR = "$git\openssl-lib"
$env:OPENSSL_INCLUDE_DIR = "$openssl\include"

# Strawberry perl (full core modules) and its gmake come first; the NDK ships a
# make.exe for its prebuilt tools; Git's usr\bin supplies sh.
$env:PATH = @(
    "$git\strawberry\perl\bin"
    "$git\strawberry\c\bin"
    "$ndk\prebuilt\windows-x86_64\bin"
    'C:\Program Files\Git\usr\bin'
    "$git\flutter\bin"
    "$git\jdk\bin"
    $env:PATH
) -join ';'

# Only the Android target gets the NDK sysroot; the Windows host build uses the
# system LLVM defaults. bindgen appends these to its own clang arguments.
$clangArgs = "--target=aarch64-linux-android29 --sysroot=$sysroot " +
    "-isystem $sysroot\usr\include -isystem $sysroot\usr\include\aarch64-linux-android " +
    "-resource-dir=$ndk\toolchains\llvm\prebuilt\windows-x86_64\lib\clang\19"
Set-Item -Path 'Env:BINDGEN_EXTRA_CLANG_ARGS_aarch64-linux-android' -Value $clangArgs
Set-Item -Path 'Env:BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android' -Value $clangArgs
