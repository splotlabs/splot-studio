@rem SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
@rem SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>
@echo off
setlocal
rem Keep the native Meson and MSVC tools separate from the MSYS2 FFmpeg build.
choco install nasm ninja -y --no-progress || exit /b 1
python -m pip install --quiet meson || exit /b 1
for /f "delims=" %%i in ('python -c "import sys; print(sys.prefix)"') do set "NATIVE_PYTHON=%%i"
if not defined NATIVE_PYTHON exit /b 1
set "PATH=%NATIVE_PYTHON%\Scripts;%ChocolateyInstall%\bin;%PATH%"
set "VSINSTALL="
for /f "usebackq tokens=*" %%i in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VSINSTALL=%%i"
if not defined VSINSTALL exit /b 1
call "%VSINSTALL%\VC\Auxiliary\Build\vcvars64.bat" || exit /b 1
set "PATH=%PATH%;C:\Program Files\Git\usr\bin"
"C:\Program Files\Git\bin\bash.exe" -c "native/vmaf/build.sh windows-x86_64"
exit /b %errorlevel%
