import { useState } from "react";
import type {
  ActivityLogEntry,
  DependencyStatusItem,
  HostDashboardSnapshot,
  NavTabId,
  ProvisionProgress,
} from "../types";
import { DownloadIcon, EyeIcon, PlayIcon, RefreshIcon, StopIcon } from "./Icons";

interface DashboardTabProps {
  snapshot: HostDashboardSnapshot;
  busyAction: string | null;
  pendingMandatoryItems: DependencyStatusItem[];
  provisionProgress: ProvisionProgress | null;
  logs: ActivityLogEntry[];
  onStart: () => void;
  onRestart: () => void;
  onStop: () => void;
  onProvisionAllMandatory: () => void;
  onNavigate: (tab: NavTabId) => void;
}

const VM_STATE_META: Record<
  HostDashboardSnapshot["vm_state"],
  { label: string; description: string; tone: "idle" | "busy" | "ok" | "live" | "warn" }
> = {
  stopped: {
    label: "Máquina Parada",
    description: "Nenhuma instância Android em execução. Recursos de GPU e RAM liberados.",
    tone: "idle",
  },
  starting: {
    label: "Iniciando...",
    description: "Subindo container Android via MuMuManager.exe em segundo plano.",
    tone: "busy",
  },
  running_virtual_display: {
    label: "Ativa no Monitor Virtual",
    description: "Isolada em Monitor Virtual IddCx (-w, -h), pronta para conexão imediata.",
    tone: "ok",
  },
  streaming: {
    label: "Transmitindo",
    description: "Sessão mTLS 1.3 + AEAD-UDP ativa com multi-touch real via scrcpy-server.",
    tone: "live",
  },
  grace_hold: {
    label: "Em Grace Hold",
    description: "Aguardando reconexão do celular antes do Auto-Stop configurado.",
    tone: "warn",
  },
};

function detectGpuVendorBadge(encoder: string): string {
  const upper = encoder.toUpperCase();
  if (upper.includes("NVIDIA") || upper.includes("NVENC")) return "NVIDIA NVENC";
  if (upper.includes("AMD") || upper.includes("AMF") || upper.includes("VCN")) return "AMD";
  if (upper.includes("INTEL") || upper.includes("QSV") || upper.includes("QUICKSYNC")) {
    return "Intel";
  }
  return "Direct3D 11";
}

function shortDependencyLabel(item: DependencyStatusItem): string {
  switch (item.id) {
    case "idd_cx_virtual_display":
      return "Driver Virtual IddCx";
    case "mu_mu_player12":
      return "MuMu Player 12";
    case "scrcpy_server":
      return "scrcpy-server v5.1";
    case "gpu_hardware_encoder":
      return "GPU Direct3D 11";
    case "cpu_virtualization":
      return "Virtualização CPU";
    case "windows_firewall":
      return "Firewall Windows";
    case "tailscale_vpn":
      return "Tailscale VPN";
  }
}

export function DashboardTab({
  snapshot,
  busyAction,
  pendingMandatoryItems,
  provisionProgress,
  logs,
  onStart,
  onRestart,
  onStop,
  onProvisionAllMandatory,
  onNavigate,
}: DashboardTabProps) {
  const [previewOpen, setPreviewOpen] = useState(false);
  const stateMeta = VM_STATE_META[snapshot.vm_state];
  const isRunning = snapshot.vm_state !== "stopped";
  const isBusy = busyAction !== null;
  const vendorBadge = detectGpuVendorBadge(snapshot.gpu_encoder);
  const isProvisioning = provisionProgress !== null;
  const canAutoProvisionAny = pendingMandatoryItems.some((item) => item.can_auto_install);
  const progressPct = provisionProgress
    ? Math.round((provisionProgress.current / Math.max(provisionProgress.total, 1)) * 100)
    : 0;

  return (
    <div className="stack-lg">
      {(pendingMandatoryItems.length > 0 || isProvisioning) && (
        <section className="setup-banner" role="status" aria-live="polite">
          <div className="setup-banner-main">
            <div>
              <div className="setup-kicker">Primeira Configuração</div>
              <strong>
                {isProvisioning
                  ? `Provisionando ${provisionProgress.current} de ${provisionProgress.total}: ${provisionProgress.activeName}`
                  : `${pendingMandatoryItems.length} ${
                      pendingMandatoryItems.length === 1
                        ? "requisito obrigatório pendente"
                        : "requisitos obrigatórios pendentes"
                    }`}
              </strong>
              <p className="muted-sm">
                Configure tudo em 1 clique para habilitar o isolamento no Monitor Virtual IddCx, MuMu Player 12 e multi-touch nativo.
              </p>
              {pendingMandatoryItems.length > 0 && (
                <div className="setup-chips">
                  {pendingMandatoryItems.map((item) => (
                    <span key={item.id} className="chip chip-warn">
                      {shortDependencyLabel(item)}
                    </span>
                  ))}
                </div>
              )}
            </div>

            <div className="summary-actions">
              {canAutoProvisionAny && (
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  disabled={isProvisioning}
                  onClick={onProvisionAllMandatory}
                >
                  <DownloadIcon className="icon-xs" />
                  {isProvisioning ? "Provisionando..." : "Provisionar Agora"}
                </button>
              )}
              <button
                type="button"
                className="btn btn-amber btn-sm"
                onClick={() => onNavigate("environment")}
              >
                Ver Detalhes
              </button>
            </div>
          </div>

          {isProvisioning && (
            <div className="progress-track" aria-label={`Progresso ${progressPct}%`}>
              <div
                className="progress-fill"
                style={{ width: `${Math.max(8, progressPct)}%` }}
              />
            </div>
          )}
        </section>
      )}

      <section className="card hero-card">
        <div className="hero-top">
          <div className="hero-status">
            <span className={`status-orb orb-${stateMeta.tone}`} aria-hidden="true" />
            <div>
              <div className="eyebrow">Instância #{snapshot.profile.vm_index} · MuMu Player 12</div>
              <h2 className="hero-title">{stateMeta.label}</h2>
              <p className="hero-desc">{stateMeta.description}</p>
            </div>
          </div>

          <div className="hero-actions">
            <button
              type="button"
              className="btn btn-primary"
              disabled={isRunning || isBusy}
              onClick={onStart}
            >
              <PlayIcon className="icon-sm" />
              {busyAction === "start" ? "Iniciando..." : "Iniciar Máquina"}
            </button>
            <button
              type="button"
              className="btn btn-secondary"
              disabled={!isRunning || isBusy}
              onClick={onRestart}
            >
              <RefreshIcon className={`icon-sm ${busyAction === "restart" ? "spin" : ""}`} />
              {busyAction === "restart" ? "Reiniciando..." : "Reiniciar"}
            </button>
            <button
              type="button"
              className="btn btn-danger"
              disabled={!isRunning || isBusy}
              onClick={onStop}
            >
              <StopIcon className="icon-sm" />
              {busyAction === "stop" ? "Parando..." : "Parar Máquina"}
            </button>
            <button
              type="button"
              className="btn btn-ghost"
              onClick={() => setPreviewOpen(true)}
            >
              <EyeIcon className="icon-sm" />
              Preview
            </button>
          </div>
        </div>
      </section>

      <section className="metrics-grid">
        <article className="card metric-card">
          <span className="metric-label">GPU / Hardware Encoder</span>
          <strong className="metric-value">{vendorBadge}</strong>
          <div className="metric-meta">
            <span className="chip chip-accent">H.264 / HEVC</span>
            <span className="muted-xs">{snapshot.gpu_encoder}</span>
          </div>
        </article>

        <article className="card metric-card">
          <span className="metric-label">Portas mTLS / UDP</span>
          <strong className="metric-value mono">
            :{snapshot.control_port} / :{snapshot.media_udp_port}
          </strong>
          <div className="metric-meta">
            <span className="chip chip-ok">mTLS 1.3</span>
            <span className="muted-xs">AEAD-UDP · MTU 1200 B</span>
          </div>
        </article>

        <article className="card metric-card">
          <span className="metric-label">Perfil de Hardware</span>
          <strong className="metric-value mono">
            {snapshot.profile.width}×{snapshot.profile.height} @ {snapshot.profile.max_fps} Hz
          </strong>
          <div className="metric-meta">
            <span className="chip chip-neutral">{snapshot.profile.cpu_cores} vCPUs</span>
            <span className="chip chip-neutral">{snapshot.profile.memory_mb} MB</span>
            {snapshot.profile.prefer_vulkan && <span className="chip chip-accent">Vulkan</span>}
          </div>
        </article>

        <article className="card metric-card">
          <span className="metric-label">Dispositivo Conectado</span>
          <strong className="metric-value">
            {snapshot.active_client ?? "Nenhum cliente"}
          </strong>
          <div className="metric-meta">
            <span className="muted-xs">
              {snapshot.paired_devices.length}{" "}
              {snapshot.paired_devices.length === 1 ? "celular pareado" : "celulares pareados"}
            </span>
            <button
              type="button"
              className="link-inline"
              onClick={() => onNavigate("pairing")}
            >
              Parear
            </button>
          </div>
        </article>
      </section>

      <section className="card">
        <div className="card-header">
          <div>
            <h3 className="card-title">Log de Operações da Sessão</h3>
            <p className="muted-xs">Eventos recentes do host e comandos IPC disparados pela interface.</p>
          </div>
          <span className="chip chip-neutral mono">
            Auto-Stop: {snapshot.auto_stop_after_disconnect_mins === 0 ? "Manual" : `${snapshot.auto_stop_after_disconnect_mins} min`}
          </span>
        </div>
        <div className="console-log" role="log" aria-live="polite">
          {logs.length === 0 ? (
            <div className="log-empty">Nenhum evento registrado ainda.</div>
          ) : (
            logs.map((entry) => (
              <div key={entry.id} className="log-line">
                <span className="log-time mono">{entry.timestamp}</span>
                <span className={`log-level log-${entry.level}`}>{entry.level.toUpperCase()}</span>
                <span className="log-msg">{entry.message}</span>
              </div>
            ))
          )}
        </div>
      </section>

      {previewOpen && (
        <div
          className="modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-labelledby="preview-modal-title"
          onClick={() => setPreviewOpen(false)}
        >
          <div className="modal-panel" onClick={(e) => e.stopPropagation()}>
            <div className="card-header">
              <div>
                <h3 id="preview-modal-title" className="card-title">
                  Preview Local (Opcional)
                </h3>
                <p className="muted-xs">
                  Visualização sob demanda do Monitor Virtual IddCx sem roubar foco nem reduzir FPS.
                </p>
              </div>
              <button
                type="button"
                className="btn btn-ghost btn-sm"
                onClick={() => setPreviewOpen(false)}
              >
                Fechar
              </button>
            </div>
            <div className="preview-surface">
              <div className="preview-badge mono">
                {snapshot.profile.width}×{snapshot.profile.height} · {snapshot.profile.dpi} DPI · {snapshot.profile.max_fps} Hz
              </div>
              <p className="preview-caption">
                {isRunning
                  ? "Pipeline de captura Windows.Graphics.Capture pronto. A superfície de espelhamento local será anexada na integração nativa D3D11."
                  : "A máquina Android está parada. Inicie a instância para habilitar o espelhamento sob demanda."}
              </p>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
