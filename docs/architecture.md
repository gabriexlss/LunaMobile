# Arquitetura Técnica — LunaMobile (v4)

## 1. Pipeline Gráfico e Multi-GPU no Windows 11
1. **Renderização 3D no Container Android (`Vulkan`):** os jogos mobile rodam acelerados por hardware na GPU do host dentro do MuMu Player 12.
2. **Isolamento em Monitor Virtual Obrigatório (`IddCx`):** a instância do emulador fica maximizada em um monitor virtual assinado posicionado na diagonal superior esquerda `(-width, -height)` e oculta da barra de tarefas (`WS_EX_TOOLWINDOW` / `ITaskbarList::DeleteTab`). Isso impede que o Windows DWM reduza o FPS em segundo plano e evita que o mouse físico escape do monitor principal.
3. **Captura Universal Direct3D 11 (`Windows.Graphics.Capture`):** captura diretamente o `render_wnd` do emulador em `ID3D11Texture2D` na VRAM (com `MinUpdateInterval` configurado para suportar 120–144 Hz no Windows 11 24H2+ e `IsBorderRequired(false)`).
4. **Codificação de Vídeo Multi-GPU (`Trait GpuVideoEncoder` em `crates/capture-video`):**
   - **NVIDIA:** `NvencBackend` (`nvEncodeAPI64.dll` direto da textura D3D11, presets Ultra-Low-Latency, H.264 e HEVC).
   - **AMD Radeon & Intel QuickSync/Arc:** `WindowsMfHwBackend` (`IMFDXGIDeviceManager` + Hardware MFT com `CODECAPI_AVLowLatencyMode`), com slot aberto para `AmfBackend` dedicado.
5. **Áudio por Processo (`crates/capture-audio`):** `WASAPI Process Loopback` filtrando apenas o `PID` da máquina Android, codificado em Opus 48 kHz estéreo (`10 ms`), com opção de silenciar a saída local do PC durante a sessão.
6. **Multi-Touch Real sem Roubar Foco (`crates/adb-touch`):** `scrcpy-server` v5.1 em modo `video=false audio=false control=true` via ADB restrito a `127.0.0.1`, injetando até 10 dedos simultâneos direto no `InputManager` do Android.

## 2. Compatibilidade Universal Android (`apps/android`)
- Baseado exclusivamente em APIs padrão do Android (`minSdk = 29`, caminho otimizado `API 30+`).
- No handshake inicial (`ClientCapabilities`), o dispositivo informa sua resolução útil real (`width × height`), `dpi`, taxa de atualização máxima (`60..144 Hz`) e decoders de hardware suportados (`MediaCodecList` — Snapdragon, MediaTek, Exynos, Tensor), permitindo ao host redimensionar o monitor virtual e o container Android sob medida.

## 3. Isolamento de Plataforma (Longevidade)
- As dependências exclusivas do Windows ficam confinadas em `env-checker`, `mumu-controller`, `capture-video` e `capture-audio` atrás de traits Rust multiplataforma (com simuladores para testes em Linux/CI), mantendo `protocol`, `host-core`, `adb-touch`, o frontend de `apps/desktop` e todo o `apps/android` desacoplados do sistema operacional do host.
