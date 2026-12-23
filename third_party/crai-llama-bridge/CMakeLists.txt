cmake_minimum_required(VERSION 3.20)
project(crai_llama_bridge LANGUAGES CXX)

if(NOT TARGET llama)
    message(FATAL_ERROR "crai_llama_bridge must be configured as a subdirectory of the pinned llama.cpp build")
endif()

add_library(crai-llama-bridge SHARED crai_llama_bridge.cpp)
target_compile_features(crai-llama-bridge PRIVATE cxx_std_17)
target_link_libraries(crai-llama-bridge PRIVATE llama)
target_include_directories(crai-llama-bridge PRIVATE "${CMAKE_SOURCE_DIR}/include")
set_target_properties(crai-llama-bridge PROPERTIES OUTPUT_NAME "crai-llama-bridge")
