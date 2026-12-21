@echo off
setlocal
rem Invoked by whisper.sh in D:\murmurio-build\native.
if exist ..\env.cmd call ..\env.cmd
set "VS=C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools"
call "%VS%\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
set "PATH=%VS%\Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja;%PATH%"
set "SRC=%1"
set "BUILD=%2"
set "TETATET_STT_LANG=en"
set "TETATET_STT_EXPECT=country"
set "TETATET_STT_BEAM=1"
set "TETATET_STT_DEVICE=cpu"
set "FLAGS=-DTETATET_STT_CUDA=OFF -DTETATET_STT_VULKAN=OFF"
if "%3"=="0" goto configure
if not exist "%CUDA_PATH%\bin\nvcc.exe" (echo Set CUDA_PATH to the portable toolkit. & exit /b 1)
if not exist "%VULKAN_SDK%\Bin\glslc.exe" (echo Set VULKAN_SDK to the Vulkan SDK. & exit /b 1)
set "PATH=%CUDA_PATH%\bin;%CUDA_PATH%\bin\x64;%VULKAN_SDK%\Bin;%PATH%"
set "FLAGS=-DTETATET_STT_REQUIRE_CUDA=ON -DTETATET_STT_REQUIRE_VULKAN=ON -DGGML_STATIC=ON -DCMAKE_CUDA_RUNTIME_LIBRARY=Static "-DCMAKE_CUDA_COMPILER=%CUDA_PATH:\=/%/bin/nvcc.exe""
set "TETATET_STT_DEVICE=cuda"
if "%SRC%"=="v1" set "TETATET_STT_DEVICE=gpu"
:configure
cmake -S "%SRC%" -B "%BUILD%" -G Ninja -UFETCHCONTENT_SOURCE_DIR_WHISPER -DCMAKE_BUILD_TYPE=Release %FLAGS% || exit /b 1
cmake --build "%BUILD%" --parallel 12 || exit /b 1
if "%3"=="0" goto test
for %%i in (cublas64_13.dll cublasLt64_13.dll) do copy /y "%CUDA_PATH%\bin\x64\%%i" "%BUILD%\bin\" >nul || exit /b 1
dumpbin /nologo /dependents "%BUILD%\bin\ggml-cuda.dll" > "%BUILD%\imports.txt" || exit /b 1
findstr /i "cudart64" "%BUILD%\imports.txt" && exit /b 1
:test
set "TETATET_STT_MODEL=%CD%\..\models\ggml-large-v3-turbo-q5_0.bin"
if "%3"=="0" set "TETATET_STT_MODEL=%CD%\..\models\ggml-small-q5_1.bin"
set "TETATET_STT_VAD=%CD%\..\models\ggml-silero-v6.2.0.bin"
set "TETATET_STT_CLIP=%CD%\%BUILD%\_deps\whisper-src\samples\jfk.wav"
for %%f in ("%TETATET_STT_MODEL%" "%TETATET_STT_VAD%" "%TETATET_STT_CLIP%") do if not exist "%%~f" (echo Missing %%~f & exit /b 1)
ctest --test-dir "%BUILD%" --output-on-failure || exit /b 1
if "%1"=="v1" exit /b 0
cmake --build "%BUILD%" --target stage || exit /b 1
