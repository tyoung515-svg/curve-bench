@echo off
rem Curve Bench preview: starts the helper (benchd) in this window. Needs administrator rights.
title Curve Bench helper - close this window to stop it
net session >nul 2>&1
if errorlevel 1 (
  echo.
  echo  Curve Bench's helper needs administrator rights to read the CPU and BIOS settings.
  echo  Right-click start-helper.cmd and choose "Run as administrator".
  echo.
  pause
  exit /b 1
)
sc query PawnIO >nul 2>&1
if errorlevel 1 (
  echo.
  echo  PawnIO driver not found. Install it from https://pawnio.eu first, then run this again.
  echo  ^(Without it the helper still starts, but CPU and board sensors are missing.^)
  echo.
)
echo Curve Bench helper is starting. Leave this window open while you use Curve Bench.
"%~dp0benchd.exe" run --console --bridge "%~dp0cb-bridge\cb-bridge.exe" --layouts-dir "%~dp0layouts"
echo.
echo Helper stopped.
pause
