# BlackFox: how the ecosystem works

**English** · [Українська](README.uk.md) · [Русский](README.ru.md)

This is a learning guide. It explains how to build your own system out of home computers, open neural networks, and AI agents, what came out of it, and what mistakes happened along the way. The 21 BlackFox projects serve as the example. All numbers come from logs, reports, and git history as of 23 December 2026.

![BlackFox atlas: project map](images/atlas-en.png)

> **Interactive version.** The same data is available in an atlas with charts and calculators. GitHub does not run such pages on its own, so download the single file and open it in a browser: [atlas.en.html](atlas/atlas.en.html). For Windows there is also [an app with the atlas inside](../../atlas-app/README.md).

## How to read this guide

- **Hearing about local models for the first time?** Start with "Words you need to know", then read in order.
- **Want to build your own?** Read "Path of a single request", "Eight lessons", and "Calculate it yourself".
- **Looking for a specific project?** Open "Project map": it has links to the code.

## The idea

Neural networks usually run in someone else's cloud. BlackFox tests a different path: models run on your own machines, data stays at home, and the cloud is connected only if you want it.

This requires four things:

1. a program that runs a model on a specific computer;
2. a center that sees all computers and decides where to send work;
3. agents that do not just answer, but also carry out steps;
4. protection so that neither a model nor another machine does anything unintended.

Each project in the ecosystem covers one of these tasks.

## Words you need to know

| Word | What it means |
| --- | --- |
| Token | A piece of text, about three to four characters. Model speed is measured in tokens per second |
| Prompt | Everything the model reads before answering |
| Context | How many tokens the model can hold in memory at once |
| Quantization | Compressing model weights. Q4 takes about half the space of Q8, but is slightly less accurate |
| KV cache | The model's memory of what it has read. Grows with the length of the conversation |
| MoE, "experts" | A model made of many parts, where only a small fraction runs for each token |
| Agent | A model-based program that carries out steps on its own: reads files, runs commands |
| MCP | A common way to give a model the tools of another program |
| RPC | Calling work on another computer over the network |
| Hub | The main program that sees all machines and assigns them work |
| Node | A computer in the cluster running the hub's program |

## Project map

```mermaid
flowchart LR
  subgraph G1["Hub and nodes"]
    HUB["BlackFox Hub"]
    AGENT["bf-agent"]
    DESK["BlackFox Desktop"]
    SHIELD["Shield and Bastion"]
  end
  subgraph G2["PC software"]
    LINK["BlackFox Link"]
    CODE["BF-Code 3"]
    MOE["bfmoe"]
    ONE["OnePC Plus"]
  end
  subgraph G3["Working with agents"]
    MH["Multi-Harness"]
    LAB["NeuroLab"]
  end
  subgraph G4["Arma 3 and AML"]
    WAR["War Architect"]
    MCP["Arma3 MCP"]
    AML["AML"]
  end
  HUB -->|"signed commands"| AGENT
  DESK --> HUB
  SHIELD --> HUB
  HUB --> LAB
  HUB -.-> AML
  LINK --> AGENT
  LINK --> MOE
  CODE --> LINK
  CODE --> MCP
  MH --> CODE
  MH --> ONE
  WAR --> MCP
```

| Project | What it does | Status | Code |
| --- | --- | --- | --- |
| BlackFox Hub | Web platform: machines, models, chats, jobs | active | [BlackFoxAI-public](https://github.com/donkon773-afk/BlackFoxAI-public) |
| bf-agent | Node program: runs models and collects readings | active | [BlackFoxAI-public](https://github.com/donkon773-afk/BlackFoxAI-public) |
| Shield and Bastion | Certificates, node keys, and user roles | active | part of the hub |
| BlackFox Desktop | Standalone window for the hub's web interface | active | not published |
| Hub on Android | Two phone clients for the hub | stopped | not published |
| BlackFox Link | Running local models on one or more PCs | active | [blackfox-link](https://github.com/donkon773-afk/blackfox-link) |
| BF-Code 3 | Coding agent powered by a local model | active | [blackfox-link](https://github.com/donkon773-afk/blackfox-link) |
| bfmoe | Custom engine for mixture-of-experts models | prototype | [blackfox-link](https://github.com/donkon773-afk/blackfox-link) |
| Strata | Third-party engine running the main model | active | external project, not part of releases |
| OnePC Plus | Several PCs as one: screens, files, compute | active | [OnePC-Plus](https://github.com/donkon773-afk/OnePC-Plus) |
| BFCloud | Window and dispatcher for cloud and local agents | active | not published |
| Browser | Browser in Rust using the Servo engine | prototype | not published |
| Shade | Lightweight task manager and file explorer | stopped | not published |
| Multi-Harness | Phone remote for AI agents | active | [BlackFox-Multi-Harness](https://github.com/donkon773-afk/BlackFox-Multi-Harness) |
| NeuroLab | Task board and spend tracking for agents | active | not published |
| TwinFiles | File manager between two PCs | active | not published |
| Antigravity Remote | Phone client for Google Antigravity | closed | [Antigravity-Remote](https://github.com/donkon773-afk/Antigravity-Remote) |
| War Architect | Builds a war in Arma 3 | active | [war-architect](https://github.com/donkon773-afk/war-architect) |
| Arma3 MCP | Arma 3 tools for AI | active | not published |
| NeroAI | Model commands squads in Arma 3 | stopped | not published |
| AML | Compact message language between models | frozen | [AML](https://github.com/donkon773-afk/AML) |

## Path of a single request

```mermaid
flowchart TD
  A["Person writes a question"] --> B["Entry: session and role"]
  B --> C["Mode: one model or several"]
  C --> D["Node selection: where the model fits"]
  D --> E["Command signature"]
  E --> F["Model responds"]
  F --> G["Program checks the answer"]
  G --> H["Memory: chat and log"]
```

1. **Person** writes in a browser, a standalone window, or from a phone.
2. **Entry.** The hub checks the session and role. Access is defined by 195 rules, and anything not listed in them is denied.
3. **Mode.** You can ask one model, all at once, build a pipeline, or assemble a council where models discuss each other's answers.
4. **Node selection.** The hub estimates model size, context, and memory speed and decides where it will fit.
5. **Signature.** The command to the node is signed and valid for ten minutes. The node rejects a foreign signature and any replay of an old command.
6. **Model** responds in chunks so text appears right away.
7. **Verification.** Arithmetic is recalculated by ordinary code, not by the model.
8. **Memory.** Chat, token usage, and security events are written to disk.

**What this teaches.** The model is one step out of eight in the system. Ordinary code does the other seven, and that code is what makes it reliable.

## Projects one by one

Lines of code are counted together with tests, blank lines, and comments.

### Hub and nodes

**BlackFox Hub** started on 18 Sep 2026 and is now written in Rust. It is the center of the system: it knows the machines and models, assigns jobs, and stores chats. It has seven operating modes and 86 built-in tools, while external programs connect via MCP. The hub compiles into a single executable.
*What it teaches:* you can keep the interface and data even if you completely replace the program underneath.

**bf-agent** runs on every PC in the cluster, launches models, and handles 44 types of hub commands. One program replaced three earlier ones.
*What it teaches:* the fewer separate programs you have on a node, the easier they are to update.

**Shield and Bastion** handle trust: the hub and node present certificates to each other, users have roles, and a node key lasts 90 days.
*What it teaches:* protection is needed inside your own network too.

**BlackFox Desktop** opens the hub interface in a standalone window. **Hub on Android** existed in two versions, a web page wrapper and a separate app, and is now stopped.
*What it teaches:* two clients for the same job double the maintenance work.

### PC software

**BlackFox Link** helps you pick a model, engine, and machine, start them, and talk to the model. It launches seven engines, splits a model across two PCs, and fixes known server failures.
*What it teaches:* most problems with local models are solved by tuning how they launch, not by switching models.

**BF-Code 3** lives inside Link. It is a coding agent: it reads and edits code, runs commands, and can roll back to a restore point. Two independent reviews found 68 issues in it; all were fixed except one narrow case.
*What it teaches:* code written with AI should be reviewed separately from whoever wrote it.

**bfmoe** is a custom engine for mixture-of-experts models, written from scratch. In one day its speed grew from 11 to 49 tok/s, and 160 out of 160 tokens matched llama.cpp's output. It is still slower than llama.cpp.
*What it teaches:* writing your own engine is useful for understanding how a model works, but catching up to a mature project is hard.

**Strata** is a third-party engine. It keeps part of the model in RAM and on SSD, so a 35 billion parameter model runs on a 12 GB GPU.

**OnePC Plus** turns several PCs into one workspace: screens, files, commands, and shared compute. Work is split only into independent parts.
*What it teaches:* a network helps a lot with work that can be cut into pieces, and very little with everything else.

**BFCloud** launches cloud and local agents and picks a runner from a knowledge base. **Browser** puts tabs to sleep after five minutes and does not yet support video or downloads. **Shade** went from its first to its last version in one day and is stopped.

### Working with agents

**Multi-Harness** turns a phone into a remote control: Claude Code, Codex, Antigravity, and Mistral Vibe run on the PC while a person directs them from afar. Agents can gather in one room and work in turns, in parallel, or with a lead.
*What it teaches:* agents from different companies need shared rules, shared memory, and one task list.

**NeuroLab** holds tasks for agents and tracks token spend. "Done" and "verified" are separate states there.
*What it teaches:* without acceptance checks, the board quickly drifts away from the code.

**TwinFiles** copies files between two PCs and checks the checksum. **Antigravity Remote** lasted two days: Google's official app came out, and the project was openly closed.
*What it teaches:* if someone else has solved the problem, stopping is cheaper than trying to catch up.

### Arma 3 and AML

**War Architect** builds a war in Arma 3: map, factions, front line, and model-driven generals. Moving to Rust sped up the map scanner from 31 to 2 minutes.

**Arma3 MCP** gives AI 53 tools: class lookup, script checks, and a bridge into the game. Edits run after human approval.

**NeroAI** is the historical root. A local model commanded squads and handled 543 requests in one night, 98.9% successfully.
*What it teaches:* the main rule of the ecosystem came from here. The model proposes, the program checks.

**AML** is a compact message language between models. It saves tokens, but small models understand it worse than JSON.
*What it teaches:* shorter does not mean clearer.

## Four months of history

| When | What happened | Why it matters |
| --- | --- | --- |
| August | AI Commanders, a mod for Arma 3 | First time a local model controls something real. Files not found; known from the author's account |
| Early September | Cluster plan and NeroAI | Review found 24 issues in the plan, and a complex bus was replaced with a simple server |
| 18–20 September | Birth of the hub | It grew inside another project, a browser translator extension |
| Late September | Shield and NeuroLab | Protection and the task board split out of the hub |
| October | Cognitive network, entry for external agents | First measurements showed the cost of complex setups |
| November | Studio, Legion, Desktop, Arma3 MCP | One 13.6K-line file was split into 26 parts |
| 11–12 December | Decision to use Rust, start of Link and bfmoe | About 64K lines were ported in 24 hours |
| 13–16 December | OnePC, Multi-Harness, War Architect in Rust | Projects were brought into one repository |
| 18 December | Live hub switched to Rust | 1.93 million log records migrated in 26.9 s |
| 18–19 December | Big engine benchmark | 61 runs on one, two, and three machines |
| 20–23 December | Public releases | Code released under the MIT license |

## Eight lessons

### 1. One GPU is almost always faster than a cluster

When a model is split across machines, layers wait for each other over the network on every token. A benchmark with the gpt-oss-20B model (MXFP4 quantization) showed this directly:

| Setup | Tokens per second |
| --- | --- |
| Single RTX 3060, Ollama | 56.4 |
| Single RTX 3060, llama.cpp | 45.4 |
| Two PCs: RTX 3060 and GTX 1060 | 38.0 |
| Three PCs, layer split | 22.3 |
| Three PCs, tensor split | 1.6 |

There was one exception: the same model with IQ4_NL quantization sped up with a second PC from 40.9 to 44.3 tok/s. A cluster is needed when a model does not fit, when there are many requests, or when data cannot leave the local network.

### 2. Latency gets in the way, not bandwidth

When splitting a model over the network, only 11.5 KB travels per token. A faster cable barely helps, while every extra millisecond of wait repeats on every token.

### 3. The program must check the model

A model can make a convincing mistake in simple addition. That is why arithmetic, access rights, and dangerous actions are decided by ordinary code.

### 4. More models do not mean a better answer

A cognitive network of several models gave 19 right answers out of 20, while one strong model gave 20 out of 20. In the first test, the network also took 7.6 times longer.

### 5. Early impressive numbers cannot be trusted

The first report on AML promised 75–78% token savings. Checking with a real tokenizer gave 38–45%. Moreover, plain JSON that sends only changes saves 61.5%.

### 6. Find the cause first, then fix

The OnePC protocol was blamed for copying files 50 times slower. In reality, the copy waited 75 seconds for a person to click "Allow" on the other PC.

### 7. A big replacement can be done safely

The hub was rewritten from Python to Rust and switched over in one go. Risk was reduced like this: both versions ran the same set of 2,428 checks (Python 2,379, Rust 2,381), and the data migration was rehearsed on a copy first.

### 8. Context memory can be compressed, but not too hard

| KV cache quantization | Memory, MiB | Facts found |
| --- | --- | --- |
| none (f16) | 576 | 3 of 3 |
| q8_0 | 306 | 3 of 3 |
| q4_0 | 162 | 1 of 3 |

The test used Qwen2.5-Coder-3B with a 16,384-token context. q8 quantization cut memory nearly in half with no visible loss, while q4 lost facts.

## Other measurements

| What was measured | Result | Conditions |
| --- | --- | --- |
| Qwen4-35B in Strata | 92.4 tok/s, median | 313 responses on 21 Dec, RTX 3060 |
| bfmoe on two PCs, 5 layers on laptop | 44 → 29 tok/s | Wi-Fi, 15 Dec |
| bfmoe on two PCs, half and half | 44 → 9 tok/s | Wi-Fi, 15 Dec |
| Window streaming in OnePC Plus | 4.57 → 117–120 fps | one PC acted as both sides |
| Running Rust hub memory | 45.6 MB | single snapshot on 23 Dec |

The PC was running other programs during the benchmark, so the numbers may be understated. Nobody measured the speed of the old Python hub, so it is not possible to say how many times faster Rust is.

## Calculate it yourself

The hub recommends a node using this formula:

```text
weights, GB  = parameters (B) × bits per weight ÷ 8
context, GB  = 0.012 × parameters × context ÷ 1000
total, GB    = weights + context + 0.6
speed        = 0.7 × bandwidth ÷ (weights + 0.3 × context)
```

**Exercise 1.** Will a 9B parameter model (Q4_K_M, 4.85 bits per weight) with an 8,192 context fit on an RTX 3060 with 12 GB and 360 GB/s memory bandwidth? How fast will it respond?

<details>
<summary>Answer</summary>

Weights: 9 × 4.85 ÷ 8 = 5.46 GB. Context: 0.012 × 9 × 8192 ÷ 1000 = 0.88 GB. Total 6.94 GB, so the model fits.

Speed: 0.7 × 360 ÷ (5.46 + 0.3 × 0.88) ≈ 44 tok/s. Measurement gave 43.9.

</details>

**Exercise 2.** One PC runs independent tests in 210 seconds. Add two more at 0.7 and 0.4 of the first one's speed. How long will the job take in the best case?

<details>
<summary>Answer</summary>

Combined speed: 1 + 0.7 + 0.4 = 2.1. Time: 210 ÷ 2.1 = 100 seconds. With a small non-splittable part and file transfer, it comes to about 102. This has not yet been measured on three real PCs.

</details>

**Exercise 3.** A model spends 30 ms computing per token. One network round trip costs 1 ms of latency and 0.09 ms of transfer. Compare one round trip per token with 24.

<details>
<summary>Answer</summary>

One round trip: 1000 ÷ (30 + 1.09) ≈ 32.2 tok/s. Twenty-four: 1000 ÷ (30 + 24 × 1.09) ≈ 17.8 tok/s. That is why it is better to split a model once instead of going over the network at every layer.

</details>

**Where the formula gets it wrong.** It underestimates mixture-of-experts models by 3–8x because it counts all weights even though only a small fraction is read per token. Check the estimate with a measurement.

## How to think about security

The main idea: no one is trusted in advance.

- **Person.** Personal account, role, and password re-entry before a dangerous action.
- **Machine.** The hub and node present certificates to each other. Commands are signed and expire quickly.
- **Model.** Commands come from an allowlist, and important edits wait for human approval.

One review turned up a useful example: with a broken certificate, the hub fell back to an unencrypted connection. Now it refuses instead. The rule is simple: if a safeguard fails, the system must stop rather than continue without it.

> [!WARNING]
> There has been no independent external security audit. Run these programs only on a network you trust, and do not expose their ports to the internet.

## Honest limitations

- This is a hobby project. Almost everything is built and tested only on Windows.
- Many "between two PCs" setups were tested on a single computer acting as both sides.
- The hub has not been load-tested, and its response time has not been measured.
- bfmoe is slower than llama.cpp, especially when reading the prompt.
- Tests were not re-run for this guide: their results come from reports.
- Events before 5 September 2026 are known only from the author's account.

## Open questions

Good topics if you want to experiment yourself:

1. What test would prove that several models together are more useful than one? The threshold should be set in advance, with at least a hundred tasks.
2. How can you accurately estimate the speed of a mixture-of-experts model before running it?
3. How much do three different PCs actually speed up builds, renders, and tests?
4. Why did the same laptop show 884 Mbit/s over Wi-Fi on one day and 314 on another?
5. Can a message language be both short and easy for a small model to understand?

## Where to start yourself

1. Install [BlackFox Link](https://github.com/donkon773-afk/blackfox-link) and run a small model on your graphics card.
2. Use the formula to estimate what model will fit, and compare the calculation with a measurement.
3. If you have several machines, bring up the [hub](https://github.com/donkon773-afk/BlackFoxAI-public) and assign them different models.
4. To control agents from a phone, try [Multi-Harness](https://github.com/donkon773-afk/BlackFox-Multi-Harness).

## Where this data comes from

Sources: git history of eleven repositories, 61 runs of the engine benchmark, a log of 342 requests to the main model, and reports inside the projects. Where sources disagreed, the verifiable one was chosen. The English and Ukrainian texts were translated from Russian by Google Antigravity and checked by Claude.
