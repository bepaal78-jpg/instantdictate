@echo off
rem Usage: build-sidecar.cmd <whisper.cpp source> <Vulkan SDK> <build dir>
setlocal
set VS=C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools
call "%VS%\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
set "VULKAN_SDK=%~2"
set "PATH=%VS%\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin;%VS%\Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja;%~2\Bin;%PATH%"
cmake -G Ninja -S "%~dp0..\sidecar" -B "%~3" -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=cl -DCMAKE_CXX_COMPILER=cl -DWHISPER_DIR="%~1" || exit /b 1
cmake --build "%~3" --target instantdictate-whisper ggml-vulkan ggml-cpu-haswell ggml-cpu-x64 -j 8 || cmake --build "%~3" -j 8 || exit /b 1
