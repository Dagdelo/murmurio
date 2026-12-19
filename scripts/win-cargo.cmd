@echo off
rem Windows half of win-cargo.sh: Visual Studio 2022 tools, Ninja and CUDA, then cargo.
rem CUDA_PATH and LIBCLANG_PATH (the folder with libclang.dll) come from D:\murmurio-build\env.cmd, local to this PC.
if exist D:\murmurio-build\env.cmd call D:\murmurio-build\env.cmd
set "VS=C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools"
call "%VS%\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
set "PATH=%VS%\Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja;%CUDA_PATH%\bin;%CUDA_PATH%\bin\x64;%USERPROFILE%\.cargo\bin;%PATH%"
rem The Visual Studio generator needs CUDA files copied into Visual Studio; Ninja doesn't.
set "CMAKE_GENERATOR=Ninja"
if defined CUDA_PATH set "CMAKE_CUDA_COMPILER=%CUDA_PATH:\=/%/bin/nvcc.exe"
cargo %*
