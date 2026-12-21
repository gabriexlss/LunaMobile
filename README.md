# LunaMobile

**LunaMobile** transforma um PC Windows 11 em um servidor/console local de execução Android invisível em segundo plano para jogos mobile pesados, controlado por um programa Desktop tradicional e acessado por qualquer smartphone ou tablet Android moderno com sensação nativa e **multi-touch real de até 10 dedos**.

## Estrutura do Monorepo

- `apps/desktop/` — Aplicativo Windows tradicional (**Tauri v2 + Rust**): Central de Verificação e Auto-Download de Dependências (`IddCx` Virtual Display, MuMu Player 12, `scrcpy-server`, Firewall/Tailscale), Painel da Máquina Android, Gerenciador de APKs e Pareamento PIN/QR.
- `apps/android/` — Cliente fino Android universal estilo Moonlight (**Kotlin nativo, Jetpack Compose, `SurfaceView` 60–144 Hz, `MediaCodec` Low-Latency, `AudioTrack` Fast Track e `MotionEvent` multi-touch bruto**).
- `crates/protocol/` — Contrato binário zero-copy compartilhado (`TCP + mTLS 1.3` para controle e `UDP + ChaCha20-Poly1305` com MTU `<= 1200 B` para vídeo, áudio e lotes multi-touch com proteção *bitmask* anti-dedo-preso).
- `crates/env-checker/` — Diagnóstico e provisionamento automático de dependências no Windows 11 com validação SHA-256.
- `crates/mumu-controller/` — Automação silenciosa via `MuMuManager.exe` e isolamento da janela em Monitor Virtual `IddCx` diagonal `(-w, -h)` sem poluir a barra de tarefas nem roubar foco.
- `crates/capture-video/` — Captura *zero-copy* via `Windows.Graphics.Capture` (`ID3D11Texture2D` Direct3D 11) compatível com GPUs **NVIDIA (`NVENC`)**, **AMD (`Media Foundation HW / AMF`)** e **Intel (`QuickSync HW`)**.
- `crates/capture-audio/` — Captura de áudio isolada por árvore de processos (`WASAPI Process Loopback`) codificada em **Opus** de baixa latência.
- `crates/adb-touch/` — Ponte ADB restrita ao loopback `127.0.0.1` comunicando-se com o `scrcpy-server` v5.1 em modo `control-only` para injeção de multi-touch nativo no `InputManager` do Android.
- `crates/host-core/` — Orquestrador de sessão, mTLS 1.3, AEAD-UDP, descoberta mDNS e gestão de memória/standby.

## Documentação Técnica e Multi-Agente (`/swarm`)

- [Arquitetura Completa (`docs/architecture.md`)](docs/architecture.md)
- [Especificação do Protocolo Binário (`docs/wire-protocol.md`)](docs/wire-protocol.md)
- [Playbook Multi-Agente `/swarm` (`docs/swarm-playbook.md`)](docs/swarm-playbook.md)
