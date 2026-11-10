# -*- mode: python ; coding: utf-8 -*-
"""PyInstaller specification for the BlackFox Tauri sidecar.

The application imports hub_server and node_agent at runtime, so both are
declared explicitly.  The shared web UI is deliberately *not* embedded here:
Tauri packages it as a resource and passes its location to the sidecar.
"""

from pathlib import Path

project_root = Path(SPECPATH).parent

a = Analysis(
    [str(project_root / "blackfox_core.py")],
    pathex=[str(project_root)],
    binaries=[],
    datas=[],
    hiddenimports=["hub_server", "node_agent", "security_store", "hub_files", "shield"],
    hookspath=[],
    hooksconfig={},
    runtime_hooks=[],
    excludes=[],
    noarchive=False,
)
pyz = PYZ(a.pure)

exe = EXE(
    pyz,
    a.scripts,
    a.binaries,
    a.zipfiles,
    a.datas,
    [],
    name="blackfox-core",
    debug=False,
    bootloader_ignore_signals=False,
    strip=False,
    upx=True,
    console=False,
)
