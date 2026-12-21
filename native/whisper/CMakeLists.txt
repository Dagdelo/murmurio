# SPDX-License-Identifier: AGPL-3.0-or-later
cmake_minimum_required(VERSION 3.24)
project(murmurio_stt LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

file(STRINGS "${CMAKE_CURRENT_SOURCE_DIR}/WHISPER_COMMIT" _pin)
foreach(_line IN LISTS _pin)
	if(_line MATCHES "^commit=([0-9a-f]+)$")
		set(WHISPER_PIN_COMMIT "${CMAKE_MATCH_1}")
	elseif(_line MATCHES "^sha256=([0-9a-f]+)$")
		set(WHISPER_PIN_SHA256 "${CMAKE_MATCH_1}")
	endif()
endforeach()
if(NOT WHISPER_PIN_COMMIT OR NOT WHISPER_PIN_SHA256)
	message(FATAL_ERROR "WHISPER_COMMIT must hold commit=<sha> and sha256=<archive sha256>")
endif()

# Everything lands in one folder so the executable finds the ggml libraries beside it.
set(CMAKE_RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin")
set(CMAKE_LIBRARY_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin")
foreach(_config Debug Release RelWithDebInfo MinSizeRel)
	string(TOUPPER "${_config}" _CONFIG)
	set(CMAKE_RUNTIME_OUTPUT_DIRECTORY_${_CONFIG} "${CMAKE_BINARY_DIR}/bin")
	set(CMAKE_LIBRARY_OUTPUT_DIRECTORY_${_CONFIG} "${CMAKE_BINARY_DIR}/bin")
endforeach()

# A static C runtime, so no Visual C++ redistributable is needed on a clean Windows 11 (5.1 of the plan).
if(MSVC OR CMAKE_CXX_COMPILER_FRONTEND_VARIANT STREQUAL "MSVC")
	set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded")
endif()

set(BUILD_SHARED_LIBS ON CACHE BOOL "" FORCE)
set(GGML_NATIVE OFF CACHE BOOL "" FORCE)
set(GGML_BACKEND_DL ON CACHE BOOL "" FORCE)
set(GGML_CPU_ALL_VARIANTS ON CACHE BOOL "" FORCE)
set(GGML_OPENMP OFF CACHE BOOL "" FORCE)
set(WHISPER_BUILD_TESTS OFF CACHE BOOL "" FORCE)
set(WHISPER_BUILD_EXAMPLES OFF CACHE BOOL "" FORCE)
set(WHISPER_BUILD_SERVER OFF CACHE BOOL "" FORCE)
set(WHISPER_CURL OFF CACHE BOOL "" FORCE)
set(WHISPER_SDL2 OFF CACHE BOOL "" FORCE)

# The Vulkan decoder is one more GGML_BACKEND_DL library (ggml-vulkan), built only when the Vulkan SDK (headers,
# loader and glslc) is found. Without it the sidecar is CPU only: Auto decodes on the CPU and an explicit GPU request
# answers gpu_unavailable. The Vulkan loader itself (vulkan-1.dll) comes with the GPU driver and is never staged.
option(TETATET_STT_VULKAN "Build the Vulkan decoder backend when the Vulkan SDK is found" ON)
option(TETATET_STT_REQUIRE_VULKAN "Fail the configure step when the Vulkan SDK is missing" OFF)
set(_tetatet_vulkan OFF)
if(TETATET_STT_VULKAN OR TETATET_STT_REQUIRE_VULKAN)
	find_package(Vulkan COMPONENTS glslc QUIET)
	if(Vulkan_FOUND AND Vulkan_glslc_FOUND)
		set(_tetatet_vulkan ON)
		message(STATUS "murmurio-stt: Vulkan SDK found, building the Vulkan decoder backend")
	elseif(TETATET_STT_REQUIRE_VULKAN)
		message(FATAL_ERROR "murmurio-stt: TETATET_STT_REQUIRE_VULKAN is on but the Vulkan SDK (with glslc) was not found")
	else()
		message(STATUS "murmurio-stt: no Vulkan SDK (with glslc) found, building the CPU decoder only")
	endif()
endif()
set(GGML_VULKAN ${_tetatet_vulkan} CACHE BOOL "" FORCE)

# The CUDA decoder is a third GGML_BACKEND_DL library (ggml-cuda), built only when nvcc and the CUDA toolkit are found,
# so a machine without them still gets Vulkan and CPU. At run time ggml lists CUDA before Vulkan: CUDA, Vulkan, CPU.
# nvcc needs cl.exe as its host compiler, so a ClangCL toolset (-T ClangCL) finds no usable CUDA and builds without it.
# The NVIDIA runtime libraries (cudart, cuBLAS, cuBLASLt) are not staged here.
option(TETATET_STT_CUDA "Build the CUDA decoder backend when the CUDA toolkit is found" ON)
option(TETATET_STT_REQUIRE_CUDA "Fail the configure step when the CUDA toolkit is missing" OFF)
set(_tetatet_cuda OFF)
if(TETATET_STT_CUDA OR TETATET_STT_REQUIRE_CUDA)
	include(CheckLanguage)
	check_language(CUDA)
	if(CMAKE_CUDA_COMPILER)
		find_package(CUDAToolkit QUIET)
	endif()
	if(CMAKE_CUDA_COMPILER AND CUDAToolkit_FOUND)
		set(_tetatet_cuda ON)
		message(STATUS "murmurio-stt: CUDA toolkit found, building the CUDA decoder backend")
	elseif(TETATET_STT_REQUIRE_CUDA)
		message(FATAL_ERROR "murmurio-stt: TETATET_STT_REQUIRE_CUDA is on but no usable CUDA toolkit (nvcc) was found")
	else()
		message(STATUS "murmurio-stt: no CUDA toolkit found, building without the CUDA decoder")
	endif()
endif()
set(GGML_CUDA ${_tetatet_cuda} CACHE BOOL "" FORCE)
set(GGML_CUDA_NCCL OFF CACHE BOOL "" FORCE)

if(WIN32 AND _tetatet_cuda)
	set(GGML_STATIC ON CACHE BOOL "" FORCE)
	set(CMAKE_CUDA_RUNTIME_LIBRARY Static)
endif()

include(FetchContent)
FetchContent_Declare(
	whisper
	URL "https://github.com/ggml-org/whisper.cpp/archive/${WHISPER_PIN_COMMIT}.tar.gz"
	URL_HASH "SHA256=${WHISPER_PIN_SHA256}"
	DOWNLOAD_EXTRACT_TIMESTAMP TRUE
)
FetchContent_MakeAvailable(whisper)
include(cmake/patch-whisper.cmake)

add_library(stt_core STATIC src/frames.cpp src/vad.cpp src/decoder.cpp src/session.cpp src/platform.cpp)
target_include_directories(stt_core PUBLIC src)
target_link_libraries(stt_core PUBLIC whisper)
if(WIN32)
	target_link_libraries(stt_core PRIVATE bcrypt)
else()
	find_package(OpenSSL REQUIRED COMPONENTS Crypto)
	target_link_libraries(stt_core PRIVATE OpenSSL::Crypto)
endif()

add_executable(murmurio-stt src/main.cpp)
target_link_libraries(murmurio-stt PRIVATE stt_core)
target_compile_definitions(murmurio-stt PRIVATE TETATET_WHISPER_COMMIT="${WHISPER_PIN_COMMIT}")

enable_testing()
add_executable(murmurio-stt-test test/test_sidecar.cpp)
target_link_libraries(murmurio-stt-test PRIVATE stt_core)
add_test(NAME sidecar COMMAND murmurio-stt-test)

if(WIN32)
	set(runtime murmurio-stt.exe ggml.dll ggml-base.dll whisper.dll)
	foreach(backend IN LISTS GGML_AVAILABLE_BACKENDS)
		if(TARGET ${backend})
			list(APPEND runtime "${backend}.dll")
		endif()
	endforeach()
	if(_tetatet_cuda)
		list(APPEND runtime cublas64_13.dll cublasLt64_13.dll)
	endif()
	add_custom_target(stage
		COMMAND ${CMAKE_COMMAND} "-DRUNTIME=${runtime}" -P "${CMAKE_CURRENT_SOURCE_DIR}/cmake/stage.cmake"
		DEPENDS murmurio-stt
		VERBATIM)
endif()
