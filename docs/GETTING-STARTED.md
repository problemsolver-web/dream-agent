# Getting started — Dream Agent 1.0.1

From zero to your first `dream run` in about ten minutes. You need
a Linux or macOS machine with a terminal. Windows is not tested
in 1.0.1 — see [the honest limits](#honest-limits) at the end.

## 1. Install Rust

Dream Agent is written in Rust. If `rustc --version` already
prints a version (1.75 or newer), skip this step.

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source ~/.cargo/env
rustc --version
```

## 2. Get Dream Agent

This guide builds the project from a source checkout. (Unsigned
binaries are on the
[releases page](https://github.com/problemsolver-web/dream-agent/releases).)
Clone the repository and enter it:

```bash
git clone https://github.com/problemsolver-web/dream-agent.git
cd dream-agent
```

When a public repository exists, this step becomes a `git clone`;
until then, do not trust any clone URL you find elsewhere.

## 3. Install the binary

```bash
./scripts/install.sh
```

This builds the release binary and installs it to
`~/.local/bin/dream`, then verifies it runs. If `~/.local/bin`
is not on your `PATH`, the script tells you how to add it:

```bash
export PATH="$HOME/.local/bin:$PATH"
```

(Prefer building by hand? `cargo build --release -p dream-cli`
and copy `target/release/dream` somewhere on your `PATH`.)

## 4. Check the install

```bash
dream doctor
```

`dream doctor` probes the machine — Rust version, `cargo` and
`git`, whether the data directory is writable, whether an API
token is set, which sandbox backend the OS can provide, and
whether Ollama is reachable — and prints a health report. It
exits non-zero when something required is broken. Optional tools
(ffmpeg, tesseract, whisper.cpp, Chromium, Docker) are reported
as information, not failures: Dream Agent works without them,
with less capability.

```text
Dream Agent 1.0.1 — doctor
  [ok  ] Rust toolchain: rustc 1.100.1 (…)
  [ok  ] Cargo build tool: cargo (…)
  [ok  ] Git: git (…)
  [ok  ] Data directory: ~/.local/share/dream-agent is writable
  [WARN] API token: DREAM_API_TOKEN is not set — the API is localhost-only, which is safe
  [ok  ] Sandbox backend: Bubblewrap — user + network namespaces
  [info] Ollama (local models): not reachable — the Demo provider runs offline instead
  …
healthy: 7 pass, 1 warn, 0 fail, 6 info
```

## 5. Run your first goal — no API key needed

Without any provider key, Dream Agent runs the **Demo provider**
offline. It plans, acts with real tools, verifies with evidence,
and reports — it just does not call a real model.

```bash
mkdir -p ~/dream-work && cd ~/dream-work
dream run "Create a file with a hello message" --mode autonomous
```

You should see a run report like this:

```text
Dream Agent 1.0.1 — mode: autonomous — workspace: ~/dream-work
Providers (fallback order): demo
=== Run report ===
status: Completed
steps: 4
  [ok ] Understand the goal: … (1 attempt(s), 1 evidence)
  [ok ] Create the deliverable file (1 attempt(s), 1 evidence)
  …
evidence items: 4
estimated cost: $0.0000 (estimate, not a bill)
duration: 123 ms
```

And `output.md` exists in the workspace. That is the whole loop:
goal → plan → act → verify with evidence → report.

Try a few more:

```bash
dream plan "Research the Rust programming language and create a file"
dream tools                    # the tool registry
dream router                   # the Intelligence Router table
dream memory search hello
dream benchmark --list         # the public benchmark suite
```

## 6. Use a real model (optional)

Set one provider key and Dream Agent uses it first, falling back
to Ollama (local) and then to Demo. Keys come from the
environment only — never from a file or a prompt.

```bash
export OPENAI_API_KEY=sk-...      # OpenAI
export ANTHROPIC_API_KEY=...      # Anthropic
export GOOGLE_API_KEY=...         # Gemini
export DEEPSEEK_API_KEY=...       # DeepSeek
export GROQ_API_KEY=...           # Groq (fast/cheap default)
export OPENROUTER_API_KEY=...     # OpenRouter
# Ollama needs no key:
ollama serve && ollama pull llama3.1
```

## 7. Open the dashboard (optional)

```bash
dream serve --open
```

This serves the web dashboard at http://127.0.0.1:8080 with the
HTTP API behind it. It binds to localhost only. If you need
another machine to reach it, use `dream serve --expose` **with**
`DREAM_API_TOKEN` set — without a token the server refuses the
non-loopback bind (unless `--i-understand-the-risk` is passed).

## Modes: what the agent may do

| Mode | Behaviour |
|---|---|
| `observe` | Read and analyse, no modifications |
| `supervised` (default) | Acts, asks approval for sensitive operations |
| `autonomous` | Acts within explicitly granted permissions |

Hard boundaries apply in every mode: publishing, spending money,
and accessing secrets always need an explicit per-action approval.
See [SECURITY.md](../SECURITY.md).

## Where things live

- Binary: `~/.local/bin/dream`
- Data (sessions, memory, journal): `~/.local/share/dream-agent`
  (override per command with `--data-dir <path>`)
- Docs: `docs/` in the repository, indexed in
  [docs/README.md](README.md)

## Next steps

- [docs/README.md](README.md) — the full documentation index
- [docs/BENCHMARKS.md](BENCHMARKS.md) — the public benchmark
  suite and how to reproduce its numbers
- [CONTRIBUTING.md](../CONTRIBUTING.md) — how to contribute
- `dream --help` — every command, with its own `--help`

## Honest limits

- Tested on Linux only. Release binaries exist for Windows and
  macOS, but nobody has tested them there yet; the desktop app
  is a scaffold that has never been compiled here.
- No hosted cloud: "remote" means another `dream serve` you run
  yourself. No Gmail/Calendar/GitHub/Slack integrations.
- No transcription/TTS/OCR engine is bundled: whisper.cpp,
  espeak-ng, tesseract and ffmpeg are system tools you install.
- No raw mouse/keyboard injection — a deliberate safety limit.
- Real provider calls need a normal network; this project's dev
  VM has a TLS-terminating proxy that rejects rustls provider
  calls (Demo/Ollama unaffected).
