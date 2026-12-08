@echo off
setlocal
cd /d "%~dp0"
echo d3d12-hostmem-bench: close games and browsers, then press a key. The run takes a few minutes.
pause >nul
d3d12-hostmem-bench.exe %*
set CODE=%ERRORLEVEL%
echo.
if "%CODE%"=="0" (echo Done. Share the .md file from the results folder: https://github.com/ZoloZiak/d3d12-hostmem-bench/issues/new?template=result.yml) else (echo Finished with exit code %CODE%. Please include this window's text when you report it.)
if exist results start "" results
pause
