import type { CheckStatus, DependencyId, PreflightReport } from "../types";
import { DownloadIcon, RefreshIcon, ShieldCheckIcon } from "./Icons";

interface EnvironmentTabProps {
  report: PreflightReport | null;
  checking: boolean;
  installingIds: DependencyId[];
  onRefresh: () => void;
  onProvision: (id: DependencyId) => void;
  onProvisionAllPending: () => void;
}

const STATUS_BADGE: Record<CheckStatus, { label: string; className: string }> = {
  ready: { label: "Pronto", className: "chip chip-ok" },
  action_required: { label: "Ação Necessária", className: "chip chip-warn" },
  installing: { label: "Instalando...", className: "chip chip-accent" },
  optional_missing: { label: "Opcional ausente", className: "chip chip-neutral" },
};

export function EnvironmentTab({
  report,
  checking,
  installingIds,
  onRefresh,
  onProvision,
  onProvisionAllPending,
}: EnvironmentTabProps) {
  const items = report?.items ?? [];
  const mandatoryItems = items.filter((i) => i.mandatory);
  const readyMandatory = mandatoryItems.filter((i) => i.status === "ready").length;
  const pendingAutoInstall = items.filter(
    (i) => i.can_auto_install && i.status !== "ready" && !installingIds.includes(i.id)
  );
  const isBatchBusy = installingIds.length > 0;

  return (
    <div className="stack-lg">
      <section className="card summary-banner">
        <div className="summary-left">
          <div className={`summary-icon ${report?.all_mandatory_ready ? "icon-ok" : "icon-warn"}`}>
            <ShieldCheckIcon className="icon-md" />
          </div>
          <div>
            <h2 className="card-title-lg">
              {report?.all_mandatory_ready
                ? "Ambiente pronto para execução invisível"
                : "Configuração do ambiente Windows 11"}
            </h2>
            <p className="muted-sm">
              {mandatoryItems.length > 0
                ? `${readyMandatory} de ${mandatoryItems.length} itens obrigatórios validados (IddCx, MuMu 12, scrcpy-server v5.1, GPU Direct3D 11 e Firewall).`
                : "Verificando dependências obrigatórias e opcionais do host..."}
            </p>
          </div>
        </div>

        <div className="summary-actions">
          <button
            type="button"
            className="btn btn-secondary"
            disabled={checking || isBatchBusy}
            onClick={onRefresh}
          >
            <RefreshIcon className={`icon-sm ${checking ? "spin" : ""}`} />
            {checking ? "Verificando..." : "Reverificar"}
          </button>
          <button
            type="button"
            className="btn btn-primary"
            disabled={pendingAutoInstall.length === 0 || isBatchBusy || checking}
            onClick={onProvisionAllPending}
          >
            <DownloadIcon className="icon-sm" />
            {isBatchBusy
              ? "Configurando..."
              : "Baixar e Configurar Automaticamente"}
          </button>
        </div>
      </section>

      <section className="card list-card">
        {items.length === 0 ? (
          <div className="empty-state">
            <p>Nenhum relatório carregado ainda. Clique em Reverificar para inspecionar o host.</p>
          </div>
        ) : (
          <ul className="dep-list">
            {items.map((item) => {
              const isInstalling =
                installingIds.includes(item.id) || item.status === "installing";
              const effectiveStatus: CheckStatus = isInstalling
                ? "installing"
                : item.status;
              const badge = STATUS_BADGE[effectiveStatus];

              return (
                <li key={item.id} className="dep-row">
                  <div className="dep-main">
                    <div className="dep-title-line">
                      <span className="dep-name">{item.display_name}</span>
                      <span
                        className={`chip ${
                          item.mandatory ? "chip-mandatory" : "chip-neutral"
                        }`}
                      >
                        {item.mandatory ? "Obrigatório" : "Opcional"}
                      </span>
                      <span className={badge.className}>{badge.label}</span>
                    </div>
                    <p className="dep-detail">{item.detail_message}</p>
                    <div className="dep-meta mono">
                      {item.detected_version && (
                        <span>Versão: {item.detected_version}</span>
                      )}
                      {item.expected_sha256 && (
                        <span>{item.expected_sha256}</span>
                      )}
                      {item.download_url && (
                        <span className="muted-xs truncate-url">{item.download_url}</span>
                      )}
                    </div>
                  </div>

                  <div className="dep-action">
                    {item.status === "ready" ? (
                      <span className="ready-mark">OK</span>
                    ) : item.can_auto_install ? (
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        disabled={isInstalling}
                        onClick={() => onProvision(item.id)}
                      >
                        <DownloadIcon className="icon-xs" />
                        {isInstalling ? "Configurando..." : "Baixar e Configurar"}
                      </button>
                    ) : (
                      <span className="muted-xs">Detecção automática</span>
                    )}
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </section>
    </div>
  );
}
