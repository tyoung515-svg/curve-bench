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
if not exist "%~dp0pawnio\RyzenSMU.bin" (
  echo.
  echo  The pawnio folder next to benchd.exe is missing or incomplete. Unzip Curve Bench again.
  echo.
)
if exist "%~dp0cb-bridge\cb-bridge.exe" (
  echo Optional plug-in found in cb-bridge\: it adds fan and board sensors the built-in bridge does not read yet.
  echo To run without it, close this window, delete the cb-bridge folder and start again.
)
echo Curve Bench helper is starting. Leave this window open while you use Curve Bench.
"%~dp0benchd.exe" run --console --layouts-dir "%~dp0layouts"
echo.
echo Helper stopped.
pause
