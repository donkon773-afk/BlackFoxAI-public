@echo off
chcp 65001 >nul
title BlackFox AI Workstation - Rust-хаб кластера
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0launch_rust_hub.ps1"
if errorlevel 1 pause
