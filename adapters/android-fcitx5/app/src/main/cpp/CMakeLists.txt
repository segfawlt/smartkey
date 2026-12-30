cmake_minimum_required(VERSION 3.20)
project(fcitx5-android-plugin-smartkey VERSION 0.4.2 LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_CXX_VISIBILITY_PRESET hidden)
set(CMAKE_VISIBILITY_INLINES_HIDDEN ON)

# Reproducible ELF links
add_link_options("LINKER:--hash-style=gnu,--build-id=none")

# Prefab fcitx5 dependency from :lib:fcitx5
find_package(fcitx5 REQUIRED CONFIG)
get_target_property(FCITX5_CMAKE_MODULES fcitx5::cmake INTERFACE_INCLUDE_DIRECTORIES)
set(CMAKE_MODULE_PATH "${FCITX5_CMAKE_MODULES}" ${CMAKE_MODULE_PATH})

find_package(ECM MODULE)
find_package(Fcitx5Core MODULE REQUIRED)
find_package(Fcitx5Utils MODULE REQUIRED)
find_package(Fcitx5Config MODULE REQUIRED)

get_filename_component(SMARTKEY_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../../../../../.." ABSOLUTE)

if(ANDROID_ABI STREQUAL "arm64-v8a")
    set(SMARTKEY_RUST_TARGET "aarch64-linux-android")
elseif(ANDROID_ABI STREQUAL "armeabi-v7a")
    set(SMARTKEY_RUST_TARGET "armv7-linux-androideabi")
elseif(ANDROID_ABI STREQUAL "x86_64")
    set(SMARTKEY_RUST_TARGET "x86_64-linux-android")
elseif(ANDROID_ABI STREQUAL "x86")
    set(SMARTKEY_RUST_TARGET "i686-linux-android")
else()
    message(FATAL_ERROR "Unsupported ANDROID_ABI: ${ANDROID_ABI}")
endif()

if(DEFINED ENV{CARGO_TARGET_DIR} AND NOT "$ENV{CARGO_TARGET_DIR}" STREQUAL "")
    get_filename_component(SMARTKEY_CARGO_TARGET_DIR "$ENV{CARGO_TARGET_DIR}" ABSOLUTE BASE_DIR "${SMARTKEY_ROOT}")
else()
    set(SMARTKEY_CARGO_TARGET_DIR "${SMARTKEY_ROOT}/target")
endif()

set(SMARTKEY_FFI_LIB "${SMARTKEY_CARGO_TARGET_DIR}/${SMARTKEY_RUST_TARGET}/release/libsmartkey_ffi.a")
set(SMARTKEY_NDK_DIR "${CMAKE_ANDROID_NDK}")
if(NOT SMARTKEY_NDK_DIR AND DEFINED ENV{ANDROID_NDK_HOME})
    set(SMARTKEY_NDK_DIR "$ENV{ANDROID_NDK_HOME}")
endif()

if(NOT SMARTKEY_NDK_DIR)
    message(FATAL_ERROR "Android NDK path not set (set CMAKE_ANDROID_NDK or ANDROID_NDK_HOME)")
endif()

find_program(CARGO_EXECUTABLE cargo HINTS "$ENV{HOME}/.cargo/bin")
if(NOT CARGO_EXECUTABLE)
    message(FATAL_ERROR "cargo not found; install Rust toolchain (rustup) to build smartkey-ffi")
endif()

find_program(CARGO_NDK_EXECUTABLE cargo-ndk HINTS "$ENV{HOME}/.cargo/bin" /usr/sbin /usr/bin)
if(NOT CARGO_NDK_EXECUTABLE)
    message(FATAL_ERROR "cargo-ndk not found; install cargo-ndk to build smartkey-ffi for Android")
endif()

get_filename_component(CARGO_BIN_DIR "${CARGO_EXECUTABLE}" DIRECTORY)
get_filename_component(CARGO_NDK_DIR "${CARGO_NDK_EXECUTABLE}" DIRECTORY)

add_custom_target(smartkey_ffi_android ALL
    COMMAND "${CMAKE_COMMAND}" -E env
        "ANDROID_NDK_HOME=${SMARTKEY_NDK_DIR}"
        "CARGO_TARGET_DIR=${SMARTKEY_CARGO_TARGET_DIR}"
        "PATH=${CARGO_BIN_DIR}:${CARGO_NDK_DIR}:$ENV{PATH}"
        "${CARGO_EXECUTABLE}" ndk --platform 23 -t "${ANDROID_ABI}" build --release --locked --no-default-features --manifest-path "${SMARTKEY_ROOT}/Cargo.toml" -p smartkey-ffi
    BYPRODUCTS "${SMARTKEY_FFI_LIB}"
    WORKING_DIRECTORY "${SMARTKEY_ROOT}"
    COMMENT "Building Rust static library libsmartkey_ffi.a for ${ANDROID_ABI}"
)

add_library(smartkey SHARED
    smartkey_android.cpp
)
add_dependencies(smartkey smartkey_ffi_android)

set_target_properties(smartkey PROPERTIES
    PREFIX "lib"
    OUTPUT_NAME "smartkey"
)

target_include_directories(smartkey PRIVATE
    "${CMAKE_CURRENT_SOURCE_DIR}"
    "${SMARTKEY_ROOT}/crates/smartkey-ffi/include"
)

target_compile_options(smartkey PRIVATE
    -Wall
    -Wextra
    -Wpedantic
)

target_link_libraries(smartkey PRIVATE
    Fcitx5::Core
    Fcitx5::Utils
    Fcitx5::Config
    "${SMARTKEY_FFI_LIB}"
    log
    dl
    m
)

target_link_options(smartkey PRIVATE
    "-Wl,--exclude-libs,ALL"
    "-Wl,-z,max-page-size=16384"
)
