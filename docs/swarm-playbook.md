# Playbook de Execução Multi-Agente (`/swarm`) — LunaMobile

Este guia define as regras estritas para agentes trabalhando em paralelo no repositório `gabriexlss/LunaMobile`.

## 1. Hierarquia e Fronteiras Exclusivas de Diretórios

| Agente | Modelo Recomendado | Diretórios sob Propriedade Exclusiva |
| :--- | :--- | :--- |
| `coordinator` | Gemini 4 Carbon (`High`) | `Cargo.toml`, `docs/`, merges na branch `main` |
| `@verifier-ci` | Gemini 4 Neon (`High`) | `.github/workflows/`, revisão de PRs e auditoria de testes/CI |
| `@lead-windows-media` | Gemini 4 Neon (`High`) | `crates/capture-video/` |
| `@lead-android-net` | Gemini 4 Neon (`High`) | `apps/android/app/src/main/kotlin/com/lunamobile/client/security/`, `capabilities/` |
| `@worker-protocol` | Gemini Helium (`xhigh`) | `crates/protocol/`, `apps/android/app/src/main/kotlin/com/lunamobile/client/protocol/` |
| `@worker-env-mumu` | Gemini Helium (`High`) | `crates/env-checker/`, `crates/mumu-controller/` |
| `@worker-audio-adb` | Gemini Helium (`xhigh`) | `crates/capture-audio/`, `crates/adb-touch/` |
| `@worker-host-net` | Gemini Helium (`xhigh`) | `crates/host-core/` |
| `@worker-desktop-ui` | Gemini Helium (`High`) | `apps/desktop/` |
| `@worker-android-stream` | Gemini Helium (`xhigh`) | `apps/android/app/src/main/kotlin/com/lunamobile/client/stream/`, `input/` |
| `@worker-android-ui` | Gemini Helium (`High`) | `apps/android/app/src/main/kotlin/com/lunamobile/client/ui/`, `discovery/` |

## 2. Regra Obrigatória de Isolamento via `git worktree`

Nenhum agente operário deve editar diretamente o checkout principal compartilhado nem fazer push direto na `main`:

```bash
mkdir -p /home/antigravity/worktrees
git -C /home/antigravity/gabriexlss/LunaMobile fetch origin
git -C /home/antigravity/gabriexlss/LunaMobile worktree add \
  /home/antigravity/worktrees/<nome-do-agente> \
  -b feat/<onda>-<nome-do-agente> origin/main
```

1. Trabalhe apenas dentro do seu diretório em `/home/antigravity/worktrees/<nome-do-agente>` e **somente nas pastas das quais você é dono**.
2. Valide localmente (`cargo test --workspace` para Rust; testes unitários/lint para frontend/Android).
3. Faça commits atômicos semânticos e envie sua branch (`git push -u origin feat/<onda>-<nome-do-agente>`), marcando `@verifier-ci` no mural do `/swarm` para inspeção dos checks no GitHub Actions (`windows-latest` MSVC + `ubuntu-latest` Android).
