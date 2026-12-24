cmake_minimum_required(VERSION 3.20)
project(fragd_desktop VERSION 0.1.0 LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_C_STANDARD 11)
set(CMAKE_C_STANDARD_REQUIRED ON)

option(FRAGD_CARGO_RELEASE "Build the Rust core with optimizations" ON)

get_filename_component(FRAGD_REPO_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../.." ABSOLUTE)
file(TO_CMAKE_PATH "${FRAGD_REPO_ROOT}" FRAGD_REPO_ROOT)
set(FRAGD_TARGET_DIR "${FRAGD_REPO_ROOT}/target")
set(FRAGD_WEB_DEV_DIR "${FRAGD_REPO_ROOT}/web")

if(FRAGD_CARGO_RELEASE)
  set(FRAGD_CARGO_FLAGS --release)
  set(FRAGD_PROFILE_DIR release)
else()
  set(FRAGD_CARGO_FLAGS)
  set(FRAGD_PROFILE_DIR debug)
endif()

find_program(CARGO_EXECUTABLE cargo
  HINTS "$ENV{CARGO_HOME}/bin" "$ENV{USERPROFILE}/.cargo/bin" "$ENV{HOME}/.cargo/bin"
  REQUIRED
)

if(WIN32)
  set(FRAGD_CORE_LIB "${FRAGD_TARGET_DIR}/${FRAGD_PROFILE_DIR}/fragd_core.dll")
  set(FRAGD_CORE_IMPLIB "${FRAGD_TARGET_DIR}/${FRAGD_PROFILE_DIR}/fragd_core.dll.lib")
elseif(APPLE)
  set(FRAGD_CORE_LIB "${FRAGD_TARGET_DIR}/${FRAGD_PROFILE_DIR}/libfragd_core.dylib")
else()
  set(FRAGD_CORE_LIB "${FRAGD_TARGET_DIR}/${FRAGD_PROFILE_DIR}/libfragd_core.so")
endif()

# Always invoke Cargo: incremental builds are quick and this keeps the native
# executable in sync with Rust source changes without a brittle dependency list.
add_custom_target(fragd_core_build ALL
  COMMAND "${CARGO_EXECUTABLE}" build -p fragd-ffi ${FRAGD_CARGO_FLAGS}
  WORKING_DIRECTORY "${FRAGD_REPO_ROOT}"
  BYPRODUCTS "${FRAGD_CORE_LIB}"
  COMMENT "Building FRAGD Rust core (${FRAGD_PROFILE_DIR})"
  VERBATIM
)

add_library(fragd_core SHARED IMPORTED)
set_target_properties(fragd_core PROPERTIES IMPORTED_LOCATION "${FRAGD_CORE_LIB}")
if(WIN32)
  set_target_properties(fragd_core PROPERTIES IMPORTED_IMPLIB "${FRAGD_CORE_IMPLIB}")
endif()

set(FRAGD_PLATFORM_SOURCES)
if(WIN32)
  list(APPEND FRAGD_PLATFORM_SOURCES "${CMAKE_CURRENT_SOURCE_DIR}/assets/fragd.rc")
endif()

add_executable(fragd WIN32 MACOSX_BUNDLE
  src/main.cpp
  ${FRAGD_PLATFORM_SOURCES}
  "${FRAGD_REPO_ROOT}/native/bridge/fragd_bridge.c"
  "${FRAGD_REPO_ROOT}/native/bridge/fragd_bridge.h"
  "${FRAGD_REPO_ROOT}/native/bridge/fragd_ffi.h"
)
add_dependencies(fragd fragd_core_build)

target_include_directories(fragd PRIVATE
  "${CMAKE_CURRENT_SOURCE_DIR}/src"
  "${CMAKE_CURRENT_SOURCE_DIR}/assets"
  "${FRAGD_REPO_ROOT}/native/bridge"
  "${FRAGD_REPO_ROOT}/third_party/webview"
  "${FRAGD_REPO_ROOT}/third_party/webview2/include"
)
target_compile_definitions(fragd PRIVATE
  FRAGD_VERSION="${PROJECT_VERSION}"
  FRAGD_DEV_WEB_DIR="${FRAGD_WEB_DEV_DIR}"
)

if(MSVC)
  target_compile_options(fragd PRIVATE $<$<COMPILE_LANGUAGE:CXX>:/utf-8 /W3>)
endif()

if(WIN32)
  target_link_libraries(fragd PRIVATE
    fragd_core
    comdlg32 ole32 shell32 shlwapi advapi32 user32 gdi32 version dwmapi
  )
elseif(APPLE)
  find_library(WEBKIT_FRAMEWORK WebKit REQUIRED)
  find_library(COCOA_FRAMEWORK Cocoa REQUIRED)
  target_link_libraries(fragd PRIVATE fragd_core "${WEBKIT_FRAMEWORK}" "${COCOA_FRAMEWORK}")
  set_target_properties(fragd PROPERTIES
    OUTPUT_NAME "FRAGD"
    MACOSX_BUNDLE_BUNDLE_NAME "FRAGD"
    MACOSX_BUNDLE_GUI_IDENTIFIER "com.zeax.fragd"
    MACOSX_BUNDLE_BUNDLE_VERSION "${PROJECT_VERSION}"
    MACOSX_BUNDLE_SHORT_VERSION_STRING "${PROJECT_VERSION}"
    BUILD_RPATH "@executable_path"
    INSTALL_RPATH "@executable_path"
  )
else()
  find_package(PkgConfig REQUIRED)
  pkg_check_modules(GTK REQUIRED IMPORTED_TARGET gtk+-3.0)
  pkg_check_modules(WEBKIT IMPORTED_TARGET webkit2gtk-4.1)
  if(NOT WEBKIT_FOUND)
    pkg_check_modules(WEBKIT REQUIRED IMPORTED_TARGET webkit2gtk-4.0)
  endif()
  find_package(Threads REQUIRED)
  target_link_libraries(fragd PRIVATE
    fragd_core
    PkgConfig::GTK
    PkgConfig::WEBKIT
    Threads::Threads
    dl m
  )
  set_target_properties(fragd PROPERTIES
    BUILD_RPATH "$ORIGIN"
    INSTALL_RPATH "$ORIGIN"
  )
endif()

# Ship the runtime library next to the executable.
add_custom_command(TARGET fragd POST_BUILD
  COMMAND "${CMAKE_COMMAND}" -E copy_if_different "${FRAGD_CORE_LIB}" "$<TARGET_FILE_DIR:fragd>"
  COMMENT "Staging FRAGD core library"
  VERBATIM
)

# Always refresh the web assets (HTML/CSS/JS/fonts) on every build, even when
# no C++ file changed.
add_custom_target(fragd_stage_web ALL
  COMMAND "${CMAKE_COMMAND}" -E copy_directory "${FRAGD_WEB_DEV_DIR}" "$<TARGET_FILE_DIR:fragd>/web"
  DEPENDS fragd
  COMMENT "Staging FRAGD web interface"
  VERBATIM
)

install(TARGETS fragd RUNTIME DESTINATION . BUNDLE DESTINATION .)
if(APPLE)
  install(FILES "${FRAGD_CORE_LIB}" DESTINATION "FRAGD.app/Contents/MacOS")
  install(DIRECTORY "${FRAGD_WEB_DEV_DIR}/" DESTINATION "FRAGD.app/Contents/MacOS/web")
else()
  install(FILES "${FRAGD_CORE_LIB}" DESTINATION .)
  install(DIRECTORY "${FRAGD_WEB_DEV_DIR}/" DESTINATION web)
endif()
