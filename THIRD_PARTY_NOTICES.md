# Third-party notices

BlackFox AI Workstation is released under the [MIT license](LICENSE). It includes or uses the components below, which keep their own licenses.

## Files included in this repository

| Component | Where | License | Notice |
|---|---|---|---|
| MapLibre GL JS 6.20.0 | `hub/web/maps/vendor/maplibre-gl.js`, `maplibre-gl-worker.mjs`, `maplibre-gl.css` | BSD-3-Clause; includes code from mapbox-gl-js 1.13 (BSD-3-Clause), glfx.js (MIT), d3-color (BSD-3-Clause) | `hub/web/maps/vendor/LICENSE-MapLibre.txt` |
| PMTiles 4.5.0 | `hub/web/maps/vendor/pmtiles.js` | BSD-3-Clause, Copyright 2021 Protomaps LLC; includes fflate (MIT, Copyright (c) 2020 Arjun Barrett) | `hub/web/maps/vendor/LICENSE-PMTiles.txt` |
| Noto Sans (glyph ranges) | `hub/web/maps/fonts/` | SIL Open Font License 1.1, Copyright 2022 The Noto Project Authors | `hub/web/maps/fonts/LICENSE-Noto-OFL.txt` |

`maplibre-gl.js` is the unmodified `dist/maplibre-gl.mjs` from the npm package, renamed.

## Map data

No map data is included. If you load OpenStreetMap extracts, the data is © OpenStreetMap contributors under the [ODbL 1.0](https://opendatacommons.org/licenses/odbl/1-0/), and the tile schema is © OpenMapTiles. Keep the attribution visible on the map.

## Fonts loaded from the network

The atlas pages request Onest, Unbounded and JetBrains Mono (SIL OFL 1.1) from Google Fonts. The fonts are not included. Without internet access the pages use system fonts.

## Rust crates

`bf-hub.exe` and `bf-agent.exe` include open-source Rust crates under MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0, bzip2-1.0.6 and CDLA-Permissive-2.0 licenses. The full list and license texts are in `THIRD_PARTY_LICENSES.txt`, which must be shipped with every binary release.

`BlackFoxAtlas.exe` (`atlas-app/`) has its own list: `atlas-app/THIRD_PARTY_LICENSES.txt`.

## Programs the hub can install or control

llama.cpp, Gitea, JupyterLab, code-server, GraphHopper, OpenWebRX+, rtl-sdr, rtl_433, readsb, AIS-catcher, SoapyRemote, Blender, draw.io and others are not part of this repository. They are downloaded or installed separately under their own licenses.

Product names and trademarks belong to their owners. This project is not affiliated with or endorsed by Bohemia Interactive, TypeSafe AI, Tailscale, Anthropic, OpenAI, Google or other companies mentioned in the interface or documentation.
