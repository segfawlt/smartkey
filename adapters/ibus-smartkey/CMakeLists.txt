cmake_minimum_required(VERSION 3.20)
project(ibus-smartkey VERSION 0.4.2 LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_CXX_VISIBILITY_PRESET hidden)
set(CMAKE_VISIBILITY_INLINES_HIDDEN ON)

include(GNUInstallDirs)

set(IBUS_LIBEXEC_DIR "${CMAKE_INSTALL_FULL_LIBDIR}/ibus" CACHE PATH "Directory for ibus-engine-smartkey executable")
set(IBUS_COMPONENT_DIR "${CMAKE_INSTALL_FULL_DATADIR}/ibus/component" CACHE PATH "Directory for IBus component XML")

find_package(PkgConfig REQUIRED)
pkg_check_modules(IBUS REQUIRED IMPORTED_TARGET ibus-1.0>=1.5.22 gio-2.0 glib-2.0 gobject-2.0)

get_filename_component(SMARTKEY_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../.." ABSOLUTE)
set(SMARTKEY_CARGO_FLAGS "--locked" CACHE STRING "Extra flags passed to cargo build (e.g. --locked or --frozen)")
set(SMARTKEY_CARGO_TARGET "" CACHE STRING "Optional Rust target triple for cross-compilation")
separate_arguments(SMARTKEY_CARGO_ARGS NATIVE_COMMAND "${SMARTKEY_CARGO_FLAGS}")

if(DEFINED ENV{CARGO_TARGET_DIR} AND NOT "$ENV{CARGO_TARGET_DIR}" STREQUAL "")
    set(SMARTKEY_CARGO_TARGET_DIR "$ENV{CARGO_TARGET_DIR}")
else()
    set(SMARTKEY_CARGO_TARGET_DIR "${SMARTKEY_ROOT}/target")
endif()

if(SMARTKEY_CARGO_TARGET)
    set(SMARTKEY_FFI_LIB "${SMARTKEY_CARGO_TARGET_DIR}/${SMARTKEY_CARGO_TARGET}/release/libsmartkey_ffi.a")
    set(SMARTKEY_CARGO_TARGET_ARGS --target "${SMARTKEY_CARGO_TARGET}")
else()
    set(SMARTKEY_FFI_LIB "${SMARTKEY_CARGO_TARGET_DIR}/release/libsmartkey_ffi.a")
    set(SMARTKEY_CARGO_TARGET_ARGS "")
endif()

find_program(CARGO_EXECUTABLE cargo HINTS "$ENV{HOME}/.cargo/bin")
if(NOT CARGO_EXECUTABLE)
    message(FATAL_ERROR "cargo not found; install Rust toolchain (rustup) to build smartkey-ffi")
endif()

add_custom_target(smartkey_ffi_build ALL
    COMMAND "${CARGO_EXECUTABLE}" build --release ${SMARTKEY_CARGO_ARGS} ${SMARTKEY_CARGO_TARGET_ARGS} --manifest-path "${SMARTKEY_ROOT}/Cargo.toml" -p smartkey-ffi
    BYPRODUCTS "${SMARTKEY_FFI_LIB}"
    WORKING_DIRECTORY "${SMARTKEY_ROOT}"
    COMMENT "Building Rust static library libsmartkey_ffi.a"
)

add_executable(ibus-engine-smartkey
    src/ibus-smartkey.cpp
)
add_dependencies(ibus-engine-smartkey smartkey_ffi_build)

target_include_directories(ibus-engine-smartkey PRIVATE
    "${CMAKE_CURRENT_SOURCE_DIR}/src"
    "${SMARTKEY_ROOT}/adapters/common"
    "${SMARTKEY_ROOT}/crates/smartkey-ffi/include"
)

target_compile_definitions(ibus-engine-smartkey PRIVATE
    SMARTKEY_VERSION="${PROJECT_VERSION}"
)

target_compile_options(ibus-engine-smartkey PRIVATE
    -Wall
    -Wextra
    -Wpedantic
)

target_link_libraries(ibus-engine-smartkey PRIVATE
    PkgConfig::IBUS
    "${SMARTKEY_FFI_LIB}"
    pthread
    dl
    m
)

target_link_options(ibus-engine-smartkey PRIVATE "-Wl,--exclude-libs,ALL")

configure_file(
    "${CMAKE_CURRENT_SOURCE_DIR}/smartkey.xml.in"
    "${CMAKE_CURRENT_BINARY_DIR}/smartkey.xml"
    @ONLY
)

install(TARGETS ibus-engine-smartkey RUNTIME DESTINATION "${IBUS_LIBEXEC_DIR}")
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/smartkey.xml" DESTINATION "${IBUS_COMPONENT_DIR}")

enable_testing()
add_executable(engine_smoke
    tests/engine_smoke.cpp
    src/ibus-smartkey.cpp
)
add_dependencies(engine_smoke ibus-engine-smartkey smartkey_ffi_build)
target_include_directories(engine_smoke PRIVATE
    "${CMAKE_CURRENT_SOURCE_DIR}/src"
    "${SMARTKEY_ROOT}/adapters/common"
    "${SMARTKEY_ROOT}/crates/smartkey-ffi/include"
)
target_compile_definitions(engine_smoke PRIVATE
    SMARTKEY_IBUS_NO_MAIN
    SMARTKEY_VERSION="${PROJECT_VERSION}"
)
target_compile_options(engine_smoke PRIVATE
    -Wall
    -Wextra
    -Wpedantic
)
target_link_libraries(engine_smoke PRIVATE
    PkgConfig::IBUS
    "${SMARTKEY_FFI_LIB}"
    pthread
    dl
    m
)
target_link_options(engine_smoke PRIVATE "-Wl,--exclude-libs,ALL")

add_test(
    NAME engine_smoke
    COMMAND engine_smoke "$<TARGET_FILE:ibus-engine-smartkey>" "${SMARTKEY_ROOT}/crates/smartkey-core/assets"
)
