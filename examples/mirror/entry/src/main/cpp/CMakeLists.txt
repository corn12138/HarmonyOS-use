cmake_minimum_required(VERSION 3.16)
project(mirror LANGUAGES CXX)
add_library(mirror SHARED mirror.cpp)
target_compile_features(mirror PRIVATE cxx_std_17)
target_compile_options(mirror PRIVATE -Wall -Wextra -Werror -Wno-unused-command-line-argument)
target_link_libraries(mirror PRIVATE libace_napi.z.so libhilog_ndk.z.so libnative_avscreen_capture.so
  libnative_media_venc.so libnative_media_core.so libnative_media_codecbase.so libnative_window.so)
