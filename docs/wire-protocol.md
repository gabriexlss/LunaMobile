# Especificação do Protocolo de Rede — LunaMobile (`wire-protocol`)

## 1. Canais de Transporte
1. **Canal de Controle (`TCP + mTLS 1.3`):** pareamento inicial TOFU via PIN/QR + certificados ECDSA P-256 (`AndroidKeyStore` <-> `rustls`), negociação `ClientCapabilities`, ciclo de vida da máquina Android, pedido de keyframe (`RequestIdr`) e telemetria. Framing: `u32 (Big-Endian length)` + JSON/binário UTF-8.
2. **Canal de Tempo Real (`UDP + ChaCha20-Poly1305`):** transporte sem *Head-of-Line blocking* para fatias de vídeo H.264/HEVC, quadros de áudio Opus e lotes de eventos multi-touch.
   - **Limite estrito de MTU (`MAX_UDP_PACKET_BYTES = 1200`):** garante zero fragmentação IP tanto em Wi-Fi local (MTU 1500) quanto dentro de túneis WireGuard/Tailscale (MTU 1280).

## 2. Cabeçalho Comum UDP (12 bytes AAD + Ciphertext + 16 bytes Poly1305 Tag)

Todos os inteiros multi-byte usam ordem **Big-Endian (Network Byte Order)**:

| Offset | Tamanho | Campo | Descrição |
| :--- | :--- | :--- | :--- |
| `0` | `u8` | `version_and_type` | Bits `7..4`: versão (`0x1`); Bits `3..0`: `PacketType` (`1=VideoFrag`, `2=AudioFrame`, `3=TouchBatch`, `4=FastFeedback`) |
| `1..4` | `u24` | `session_id` | Identificador de 24 bits da sessão ativa |
| `4..12` | `u64` | `packet_seq` | Contador monotônico usado na construção do nonce AEAD e janela anti-replay |
| `12..N` | `<= 1172 B` | `payload` | Payload cifrado específico do `PacketType` |
| `N..N+16` | `16 B` | `auth_tag` | Tag de autenticação `Poly1305` (no modo PoC/loopback de teste, tag zerada opcional) |

## 3. Payloads Internos

### 3.1. `VideoFrag` (`PacketType = 1`, Header de 15 bytes + dados NAL `<= 1157 B`)
- `frame_id: u32` (4 B)
- `pts_us: u64` (8 B)
- `flags: u8` (`0x01 = KEYFRAME`, `0x02 = CODEC_CONFIG`, `0x04 = END_OF_FRAME`)
- `frag_index: u8` (0..255)
- `frag_count: u8` (1..255)
- `nal_chunk: [u8]`

### 3.2. `AudioFrame` (`PacketType = 2`, Header de 10 bytes + quadro Opus)
- `audio_seq: u16` (2 B)
- `pts_us: u64` (8 B)
- `opus_data: [u8]` (tipicamente 80–160 bytes para 10–20 ms @ 48 kHz estéreo)

### 3.3. `TouchBatch` (`PacketType = 3`, Header de 8 bytes + `8 B * pointer_count`)
- `batch_seq: u16` (2 B)
- `action: u8` (`0=Down`, `1=Up`, `2=Move`, `3=Cancel`, `5=PointerDown`, `6=PointerUp`)
- `action_pointer_id: u8` (0..9)
- `pointer_count: u8` (1..10)
- `flags: u8` (reservado = 0)
- `active_pointers_bitmask: u16` (bit `i` = 1 indica que `pointer_id == i` continua tocando a tela)
- Seguido por `pointer_count` entradas de 8 bytes:
  - `pointer_id: u8`
  - `tool_type: u8` (`1 = Finger`)
  - `x: u16` (coordenada `0..frame_width`)
  - `y: u16` (coordenada `0..frame_height`)
  - `pressure_u16: u16` (`0..65535`)
