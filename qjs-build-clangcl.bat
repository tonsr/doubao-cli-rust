@echo off
rem ===========================================================
rem  Windows 走 MSVC ABI：用 clang-cl 编 QuickJS（cl 不支持 __attribute__ 等 GNU 扩展）
rem  产物 qjs-prebuilt\libqjs.lib，rust msvc 目标直接 -l qjs 链接
rem  需要：VS2022（vcvars64 提供 INCLUDE/LIB）+ clang-cl（LLVM in VS 或独立安装）
rem
rem  平台差异补丁：
rem   - /I src\msvc_compat   补 <sys/time.h>（gettimeofday）
rem   - /FI malloc.h         补 alloca（MSVC 叫 _alloca，malloc.h 里有 #define）
rem   - quickjs.c 额外 /DEMSCRIPTEN：源码里 CONFIG_ATOMICS 只要非 EMSCRIPTEN 就开，
rem     会拉 <pthread.h>（MSVC 没有）。签名场景不用 Atomics.*，关掉即可；
rem     副带 DIRECT_DISPATCH=0（switch 分派，功能等价，略慢）
rem ===========================================================
setlocal enabledelayedexpansion
cd /d "%~dp0"

if not defined INCLUDE (
  set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
  if exist "!VSWHERE!" (
    for /f "usebackq delims=" %%i in (`"!VSWHERE!" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VS=%%i"
  )
  if defined VS (
    call "!VS!\VC\Auxiliary\Build\vcvars64.bat" >nul 2>&1
  )
)

set "CC=clang-cl"
where clang-cl >nul 2>&1
if errorlevel 1 (
  if exist "%ProgramFiles%\LLVM\bin\clang-cl.exe" set "CC=%ProgramFiles%\LLVM\bin\clang-cl.exe"
)
if not defined CC (
  echo [qjs] 找不到 clang-cl，无法编 QuickJS
  exit /b 2
)
echo [qjs] CC=%CC%

set "CFLAGS=/nologo /O2 /DNDEBUG /D_CRT_SECURE_NO_WARNINGS /D_CRT_NONSTDC_NO_WARNINGS /DCONFIG_VERSION=\"2025-04-26\" /I qjs-src /I src\msvc_compat /FI malloc.h /w"

del /q *.obj 2>nul

echo [qjs] qjs-src\quickjs.c (EMSCRIPTEN 关 Atomics)
"%CC%" %CFLAGS% /DEMSCRIPTEN /c qjs-src\quickjs.c
if errorlevel 1 exit /b 1

for %%f in (qjs-src\cutils.c qjs-src\dtoa.c qjs-src\libregexp.c qjs-src\libunicode.c src\qs_shim.c src\qs_host.c) do (
  echo [qjs] %%f
  "%CC%" %CFLAGS% /c "%%f"
  if errorlevel 1 exit /b 1
)

if not exist qjs-prebuilt mkdir qjs-prebuilt
where lib.exe >nul 2>&1
if errorlevel 1 (
  echo [qjs] 找不到 lib.exe（需 vcvars64）
  exit /b 3
)
lib /nologo /OUT:qjs-prebuilt\libqjs.lib quickjs.obj cutils.obj dtoa.obj libregexp.obj libunicode.obj qs_shim.obj qs_host.obj
if errorlevel 1 (
  echo [qjs] lib 打包失败
  exit /b 1
)
copy /Y qjs-prebuilt\libqjs.lib qjs-prebuilt\qjs.lib >nul
del /q *.obj 2>nul
for %%s in (qjs-prebuilt\libqjs.lib) do echo [qjs] built %%~fs
exit /b 0
