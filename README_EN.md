# BlackFox AI Workstation

[Русский](README.md) · English

A self-hosted web platform for a cluster of local language models. Connect OpenAI-compatible inference servers such as LM Studio, llama.cpp, Ollama or vLLM to one hub, use a shared chat interface, and manage models, tasks, memory and development sessions.

This update includes the current hub and node agent, the MCP gateway and stdio bridge, Studio, agent systems, task management, the model runtime, a browser/PWA interface, and three interactive atlases: neural networks, BlackFox and Jev.

## Screenshots

A demo hub with two llama.cpp nodes on one PC and a small Qwen3-0.6B model. The interface is shown in Russian; English is available from the language selector.

<table>
  <tr>
    <td align="center" valign="top"><a href="docs/screenshots/chat.png"><img src="docs/screenshots/chat.png" width="420" alt="Chat with a local model"></a><br><sub>Chat with a local model</sub></td>
    <td align="center" valign="top"><a href="docs/screenshots/telemetry.png"><img src="docs/screenshots/telemetry.png" width="420" alt="Cluster map and telemetry"></a><br><sub>Cluster map and telemetry</sub></td>
  </tr>
  <tr>
    <td align="center" valign="top"><a href="docs/screenshots/models.png"><img src="docs/screenshots/models.png" width="420" alt="Models on a node and memory estimate"></a><br><sub>Models on a node and memory estimate</sub></td>
    <td align="center" valign="top"><a href="docs/screenshots/terminal.png"><img src="docs/screenshots/terminal.png" width="420" alt="Terminal and network diagram"></a><br><sub>Terminal and network diagram</sub></td>
  </tr>
  <tr>
    <td align="center" valign="top"><a href="docs/screenshots/agents.png"><img src="docs/screenshots/agents.png" width="420" alt="Agent systems"></a><br><sub>Agent systems</sub></td>
    <td align="center" valign="top"><a href="docs/screenshots/atlases.png"><img src="docs/screenshots/atlases.png" width="420" alt="Atlas library"></a><br><sub>Atlas library</sub></td>
  </tr>
  <tr>
    <td align="center" valign="top"><a href="docs/screenshots/atlas-neural.png"><img src="docs/screenshots/atlas-neural.png" width="420" alt="Neural network atlas"></a><br><sub>Neural network atlas</sub></td>
    <td align="center" valign="top"><a href="docs/screenshots/atlas-cluster.png"><img src="docs/screenshots/atlas-cluster.png" width="420" alt="BlackFox cluster atlas"></a><br><sub>BlackFox cluster atlas</sub></td>
  </tr>
</table>

## Start

Requires Python 3.10+; Python 3.12 is used for release verification. The hub core uses only the standard library. Optional desktop automation and inference backends have their own requirements.

```sh
python hub_server.py 8765
```

Open `http://127.0.0.1:8765/` on the hub computer. Enter the one-time setup code shown in the local launch console and choose your own owner password. Configure your inference endpoints in the hub; the example local endpoints do not start a model server. No ready-made passwords, provider API keys, MCP tokens or certificates are supplied.

Use the **RU / EN** selector in the header or sign-in dialog. The preference is saved locally and applies to the atlases. You can also open `/?lang=en` or `/?lang=ru`. English text is bundled and works without a translation service. User messages, model responses, commands and input values remain in their original language.

English educational text was prepared with offline machine translation and terminology corrections. Russian source text remains available for checking technical wording. The calculations and interactive logic are shared by both languages.

## MCP

The gateway is disabled by default. Enable it through the hub's administration UI and issue your own scoped BlackFox token. MCP itself does not require a cloud-model API key. Use `blackfox_mcp_stdio.py --help` for the local stdio bridge. Cloud integrations are optional and need credentials supplied by the operator; no configured cloud accounts are included.

## Editions and data

The public edition retains the platform's security functions. Developer-only system-security chapters and their teaching modules are replaced with `[Данные Удалены]SCP` / `[DATA EXPUNGED]SCP`. The private edition retains the complete documentation and atlases. Both editions exclude operational data, credentials, certificates, conversations, logs and local caches.

The runtime creates `data/` locally. Keep it and its backups private. Use your own trusted network and HTTPS configuration when connecting other devices. Local-only model operation does not require a cloud subscription.

## Verification

```sh
python -m pip install pytest
python -m pytest
```

Some checks are platform-specific. The workflow runs a focused platform suite; see `docs/RELEASE_2026-11-10.md` for the checks actually executed for this release and any known failures. A workflow definition is not evidence that a run passed.

To rebuild the atlas pages from their sources using Git Bash, run `sh atlas/build.sh`. The build preserves the offline language catalogs and copies the pages into the hub.

## License

[MIT](LICENSE). Third-party tools and model services retain their respective licenses.
