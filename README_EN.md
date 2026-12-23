# BlackFox AI Workstation

[Русский](README.md) · English

A self-hosted web platform for a cluster of local language models. One hub connects your PCs and their inference servers (llama.cpp, LM Studio, Ollama, vLLM or any server with an OpenAI-compatible API) and gives you chat, models, telemetry, tasks, memory and a development workspace in the browser.

**The hub is now written in Rust.** It is a single `bf-hub.exe` with the web interface inside; the hub itself does not need Python. The previous Python version is kept in the [`python-hub`](https://github.com/donkon773-afk/BlackFoxAI-public/tree/python-hub) branch and is no longer developed.

> **Status: experimental (0.1.0).** Built and tested on Windows 10/11 x64 only. Expect rough edges.

> [!NOTE]
> **🇬🇧 A note from the author**
>
> Hi to anyone who clicked the wrong link and ended up here. I'm a beginner "vibe coder" (lol) from Ukraine, and everything you see here is my new hobby, which I picked up in summer 2026. Fair warning: I build all of this mostly for my own needs. A random idea pops into my head, and I start hammering the keyboard like a maniac at night, while something explodes over the rooftops again.
>
> The big idea: an ecosystem for running and managing LLMs comfortably, using every method available, on a tight budget. Long story short, money's tight. Have you SEEN RAM prices?? :(
>
> I'm not chasing attention or stars, but I'll be glad if any of this turns out useful to someone.

<details>
<summary>🇺🇦 Від автора (українською)</summary>

Привіт тим, хто випадково натиснув не те посилання й опинився тут. Я «вайбкодер»-початківець (лол) з України, і все, що ви тут бачите, це моє нове захоплення, яким я займаюся з літа 2026 року. Одразу попереджаю: усе це я роблю насамперед під власні потреби. Приходить випадкова ідея, і я починаю маніакально гамселити по клавішах уночі, поки над дахом знову щось вибухає.

Головна ідея: екосистема для зручного запуску й керування LLM усіма доступними способами за обмеженого бюджету. Коротше, грошей мало. Ви взагалі бачили ціни на пам'ять?? :(

Я не женуся за увагою та зірочками, але буду радий, якщо мої напрацювання комусь знадобляться.

</details>

<details>
<summary>🇷🇺 От автора (на русском)</summary>

Привет тем, кто случайно нажал не ту ссылку и оказался здесь. Я начинающий «вайб-кодер» (лол) из Украины, и всё, что вы тут видите, это моё новое увлечение, которым я занимаюсь с лета 2026 года. Сразу предупреждаю: всё это я делаю в первую очередь под свои нужды. Приходит случайная идея, и я начинаю маниакально долбить по клавишам ночью, пока над крышей что-то опять взрывается.

Основная идея: экосистема для удобного запуска и управления LLM всеми доступными способами при ограниченном бюджете. Короче, денег мало. Вы вообще видели цены на память?? :(

Я не гонюсь за вниманием и звёздочками, но буду рад, если мои наработки кому-то пригодятся.

</details>

## Screenshots

Taken with demo data; the interface is also available in English.

**Terminal: network map and nodes**

![Terminal: network map and nodes](docs/screenshots/terminal.png)

**Nodes and telemetry**

![Nodes and telemetry](docs/screenshots/nodes.png)

**Model orchestrator**

![Model orchestrator](docs/screenshots/orchestrator.png)

**86 tools that need no AI**

![86 tools that need no AI](docs/screenshots/toolbox.png)

**Built-in guide**

![Built-in guide](docs/screenshots/help.png)

**Interactive atlases**

![Interactive atlases](docs/screenshots/atlases.png)

## 📚 Learning guide

How the whole BlackFox ecosystem works: 21 projects, history, benchmarks, lessons and exercises with answers. Read it in [English](docs/guide/README.md) · [Ukrainian](docs/guide/README.uk.md) · [Russian](docs/guide/README.ru.md). The folder also holds an interactive atlas, one file per language. For Windows there is [an app with the atlas inside](atlas-app/README.md).

## Features

- **Nodes and models**: add a PC with one command, see its CPU, RAM, GPU and running models, start and stop llama.cpp with saved profiles, download GGUF models.
- **Chat and orchestration**: chat with any node, or let several models draft, review and combine an answer. Cloud models are optional and use your own keys.
- **Development workspace**: terminal, code sessions in isolated Git worktrees, approval of commands before they run.
- **Memory, files and tasks**: shared memory with search, attachments (PDF, Office, archives), a task queue with history.
- **MCP gateway**: connect Claude, Codex and other MCP clients to the hub with scoped tokens. Off by default.
- **Accounts and protection**: roles, sessions, signed commands to nodes, a tamper-evident security log, optional mutual TLS between the hub and nodes.
- **Interface**: Russian, English and Ukrainian; works as a PWA on a phone. Three interactive atlases: neural networks, BlackFox and Jev.

## Requirements

| | |
|---|---|
| Hub | Windows 10/11 x64 |
| Windows nodes | Windows 10/11 x64, `bf-agent.exe` (no Python) |
| macOS and Linux nodes | Python 3.9+, the Python agent from `python-agent/` |
| Other devices | [Tailscale](https://tailscale.com/) is the supported way to reach the hub and nodes |
| Models | your own inference server or llama.cpp on a node; no models are included |
| Building | Rust 1.95+ and Visual Studio Build Tools with the C++ workload |

## Build

```powershell
git clone https://github.com/donkon773-afk/BlackFoxAI-public
cd BlackFoxAI-public
cargo build --release --locked -p bf-hub -p bf-agent
```

The programs appear in `target\release`: `bf-hub.exe` and `bf-agent.exe`. Keep them in one folder: the hub installs and updates Windows nodes from the `bf-agent.exe` next to it.

## Run

```powershell
.\bf-hub.exe          # port 8765
.\bf-hub.exe 9000     # another port
```

1. On the first start the hub prints a one-time setup code `BFS-…`.
2. Open `http://127.0.0.1:8765/` on the same computer, enter the code and choose an owner password.
3. Open **Admin**, find the platform connection card, press **Add node** and run the command it shows on the other PC.

Data is stored in `data\` next to the program (or in `BLACKFOX_DATA`). Keep this folder and its backups private. Stop the hub with Ctrl+C. Forgot the password: `bf-hub.exe --reset-auth` on the hub computer.

By default the hub accepts connections only from the same computer and from your Tailscale network. Access from the local network is off until you allow it in the settings. Do not expose the port to the internet.

### macOS and Linux nodes

There is no Rust agent for these systems yet. Copy `node_agent.py` and `shield.py` from `python-agent/` next to `bf-hub.exe`; the "Add node" window then also shows a command for macOS and Linux. Without these files it shows the reason instead.

## Honest limitations

- The hub is built and tested only on Windows x64. The code has Unix branches, but a hub on macOS or Linux has not been verified.
- macOS and Linux nodes run on the older Python agent.
- Agent systems are not part of this repository. They and the lab tab need Python on the hub computer.
- The Arma 3 section is not part of the public version.
- Some sections drive external programs that are not included: SDR radio, offline maps, the Linux workshop VM, Blender and draw.io.
- The BlackFox atlas describes the earlier Python hub. Developer-only chapters on system security are replaced with `[DATA EXPUNGED]SCP`. English texts were machine-translated and then corrected.
- The code comments and most developer notes are in Russian.
- This is a hobby project. It has had no independent security audit.

## Moving from the Python version

The Rust hub reads the same `data` folder and keeps serving nodes with the Python agent. Stop the Python hub, make a copy of `data`, then start `bf-hub.exe` with `BLACKFOX_DATA` pointing to that folder. Keep the copy until you are sure everything works.

## Repository layout

| Folder | Contents |
|---|---|
| `hub/crates` | the hub: `bf-hub`, storage `bf-db` and `bf-store`, protocol `bf-proto` |
| `hub/web` | web interface, embedded into `bf-hub.exe` |
| `hub/defaults`, `hub/registry` | default settings and catalogs |
| `crates/bf-agent`, `crates/bf-core` | node agent for Windows |
| `link/crates` | shared libraries from [BlackFox Link](https://github.com/donkon773-afk/blackfox-link) |
| `python-agent` | node agent for macOS and Linux |

Tests: `cargo test --locked`.

## 🦊 BlackFox ecosystem

| Project | What it is |
|---|---|
| [BlackFox Link](https://github.com/donkon773-afk/blackfox-link) | Several PCs as one local AI workstation: one LLM across machines, plus the BFCode agent |
| [BlackFox AI Workstation](https://github.com/donkon773-afk/BlackFoxAI-public) | Web platform for a cluster of local LLMs: one-file hub in Rust, node agents, PWA |
| [OnePC Plus](https://github.com/donkon773-afk/OnePC-Plus) | Links your Windows PCs: files, programs, shared compute, remote windows, AI agent |
| [BlackFox Multi-Harness](https://github.com/donkon773-afk/BlackFox-Multi-Harness) | Android remote for Claude Code, Codex, Antigravity and Mistral Vibe on your PC |
| [Antigravity Remote](https://github.com/donkon773-afk/Antigravity-Remote) | Unofficial Android client for Google Antigravity on your PC |

## License

[MIT](LICENSE). Third-party components keep their own licenses: see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
