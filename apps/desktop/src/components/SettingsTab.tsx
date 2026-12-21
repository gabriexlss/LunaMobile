import { useEffect, useState } from "react";
import type { HostDashboardSnapshot, UpdateVmSettingsInput } from "../types";

interface SettingsTabProps {
  snapshot: HostDashboardSnapshot;
  saving: boolean;
  onSave: (settings: UpdateVmSettingsInput) => Promise<void>;
}

const RESOLUTION_PRESETS = [
  { label: "FHD 16:9", width: 1920, height: 1080, dpi: 400 },
  { label: "Phone 19.5:9", width: 2340, height: 1080, dpi: 420 },
  { label: "Phone 20:9", width: 2400, height: 1080, dpi: 440 },
  { label: "QHD+ Tablet", width: 2560, height: 1600, dpi: 320 },
];

const FPS_OPTIONS = [60, 120, 144];
const RAM_PRESETS = [2048, 4096, 6144, 8192];
const AUTO_STOP_PRESETS = [
  { label: "Manual", value: 0 },
  { label: "5 min", value: 5 },
  { label: "10 min", value: 10 },
  { label: "15 min", value: 15 },
  { label: "30 min", value: 30 },
  { label: "60 min", value: 60 },
];

function snapshotToDraft(snapshot: HostDashboardSnapshot): UpdateVmSettingsInput {
  return {
    profile: { ...snapshot.profile },
    auto_stop_after_disconnect_mins: snapshot.auto_stop_after_disconnect_mins,
    mute_host_audio_on_stream: snapshot.mute_host_audio_on_stream,
  };
}

export function SettingsTab({ snapshot, saving, onSave }: SettingsTabProps) {
  const [draft, setDraft] = useState<UpdateVmSettingsInput>(() =>
    snapshotToDraft(snapshot)
  );

  useEffect(() => {
    setDraft(snapshotToDraft(snapshot));
  }, [snapshot]);

  const isDirty = JSON.stringify(draft) !== JSON.stringify(snapshotToDraft(snapshot));

  const updateProfile = <K extends keyof UpdateVmSettingsInput["profile"]>(
    key: K,
    value: UpdateVmSettingsInput["profile"][K]
  ) => {
    setDraft((prev) => ({
      ...prev,
      profile: { ...prev.profile, [key]: value },
    }));
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    await onSave(draft);
  };

  return (
    <form className="stack-lg" onSubmit={handleSubmit}>
      <div className="settings-grid">
        <section className="card">
          <div className="card-header">
            <div>
              <h3 className="card-title">Processador &amp; Memória</h3>
              <p className="muted-xs">Alocação de hardware enviada ao MuMuManager.exe.</p>
            </div>
            <span className="chip chip-neutral mono">VM #{draft.profile.vm_index}</span>
          </div>

          <div className="form-group">
            <div className="label-row">
              <label htmlFor="vm-cores">vCPUs da Máquina Android</label>
              <strong className="mono">{draft.profile.cpu_cores} núcleos</strong>
            </div>
            <input
              id="vm-cores"
              type="range"
              min={2}
              max={12}
              step={1}
              value={draft.profile.cpu_cores}
              onChange={(e) => updateProfile("cpu_cores", Number(e.target.value))}
            />
            <div className="range-hints mono">
              <span>2</span>
              <span>4 (rec.)</span>
              <span>8</span>
              <span>12</span>
            </div>
          </div>

          <div className="form-group">
            <div className="label-row">
              <label htmlFor="vm-ram">Memória RAM (MB)</label>
              <strong className="mono">{draft.profile.memory_mb} MB</strong>
            </div>
            <input
              id="vm-ram"
              type="number"
              min={1024}
              max={32768}
              step={512}
              className="input mono"
              value={draft.profile.memory_mb}
              onChange={(e) => updateProfile("memory_mb", Number(e.target.value))}
            />
            <div className="preset-row">
              {RAM_PRESETS.map((mb) => (
                <button
                  key={mb}
                  type="button"
                  className={`pill-btn mono ${
                    draft.profile.memory_mb === mb ? "active" : ""
                  }`}
                  onClick={() => updateProfile("memory_mb", mb)}
                >
                  {mb} MB
                </button>
              ))}
            </div>
            {draft.profile.memory_mb > 6144 && (
              <p className="hint-warn">
                Em hosts com 16 GB de RAM, valores acima de 6144 MB podem acionar hibernação preventiva se o uso passar de 88%.
              </p>
            )}
          </div>

          <div className="form-group">
            <label htmlFor="vm-index">Índice da Instância MuMu</label>
            <input
              id="vm-index"
              type="number"
              min={0}
              max={15}
              className="input mono"
              value={draft.profile.vm_index}
              onChange={(e) => updateProfile("vm_index", Math.max(0, Number(e.target.value)))}
            />
          </div>
        </section>

        <section className="card">
          <div className="card-header">
            <div>
              <h3 className="card-title">Display Virtual &amp; Renderização</h3>
              <p className="muted-xs">Dimensões do Monitor Virtual IddCx e pipeline gráfico.</p>
            </div>
          </div>

          <div className="form-group">
            <span className="field-label">Presets Rápidos</span>
            <div className="preset-row wrap">
              {RESOLUTION_PRESETS.map((preset) => {
                const active =
                  draft.profile.width === preset.width &&
                  draft.profile.height === preset.height;
                return (
                  <button
                    key={preset.label}
                    type="button"
                    className={`pill-btn ${active ? "active" : ""}`}
                    onClick={() =>
                      setDraft((prev) => ({
                        ...prev,
                        profile: {
                          ...prev.profile,
                          width: preset.width,
                          height: preset.height,
                          dpi: preset.dpi,
                        },
                      }))
                    }
                  >
                    {preset.label}
                  </button>
                );
              })}
            </div>
          </div>

          <div className="triple-row">
            <div className="form-group">
              <label htmlFor="vm-width">Largura (px)</label>
              <input
                id="vm-width"
                type="number"
                min={320}
                max={4096}
                className="input mono"
                value={draft.profile.width}
                onChange={(e) => updateProfile("width", Number(e.target.value))}
              />
            </div>
            <div className="form-group">
              <label htmlFor="vm-height">Altura (px)</label>
              <input
                id="vm-height"
                type="number"
                min={240}
                max={4096}
                className="input mono"
                value={draft.profile.height}
                onChange={(e) => updateProfile("height", Number(e.target.value))}
              />
            </div>
            <div className="form-group">
              <label htmlFor="vm-dpi">DPI</label>
              <input
                id="vm-dpi"
                type="number"
                min={120}
                max={640}
                className="input mono"
                value={draft.profile.dpi}
                onChange={(e) => updateProfile("dpi", Number(e.target.value))}
              />
            </div>
          </div>

          <div className="form-group">
            <span className="field-label">Taxa de Quadros Alvo (FPS)</span>
            <div className="segmented">
              {FPS_OPTIONS.map((fps) => (
                <button
                  key={fps}
                  type="button"
                  className={`seg-btn mono ${draft.profile.max_fps === fps ? "active" : ""}`}
                  onClick={() => updateProfile("max_fps", fps)}
                >
                  {fps} FPS
                </button>
              ))}
            </div>
          </div>

          <label className="toggle-row">
            <div>
              <span className="toggle-title">Aceleração gráfica Vulkan</span>
              <span className="muted-xs">
                Recomendado para jogos 3D pesados com menor overhead de CPU.
              </span>
            </div>
            <input
              type="checkbox"
              className="switch-input"
              checked={draft.profile.prefer_vulkan}
              onChange={(e) => updateProfile("prefer_vulkan", e.target.checked)}
            />
          </label>
        </section>

        <section className="card span-2">
          <div className="card-header">
            <div>
              <h3 className="card-title">Áudio do Host &amp; Auto-Stop</h3>
              <p className="muted-xs">
                Políticas de áudio local (WASAPI Process Loopback) e desligamento automático após desconexão.
              </p>
            </div>
          </div>

          <div className="settings-split">
            <label className="toggle-row">
              <div>
                <span className="toggle-title">
                  Silenciar áudio do Android no PC durante transmissão
                </span>
                <span className="muted-xs">
                  Mantém o som apenas no celular via Opus 48 kHz estéreo, sem vazar nos alto-falantes do Windows.
                </span>
              </div>
              <input
                type="checkbox"
                className="switch-input"
                checked={draft.mute_host_audio_on_stream}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    mute_host_audio_on_stream: e.target.checked,
                  }))
                }
              />
            </label>

            <div className="form-group">
              <div className="label-row">
                <label htmlFor="auto-stop-mins">Auto-Stop pós-desconexão</label>
                <strong className="mono">
                  {draft.auto_stop_after_disconnect_mins === 0
                    ? "Desativado"
                    : `${draft.auto_stop_after_disconnect_mins} min`}
                </strong>
              </div>
              <input
                id="auto-stop-mins"
                type="number"
                min={0}
                max={240}
                className="input mono"
                value={draft.auto_stop_after_disconnect_mins}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    auto_stop_after_disconnect_mins: Math.max(0, Number(e.target.value)),
                  }))
                }
              />
              <div className="preset-row wrap">
                {AUTO_STOP_PRESETS.map((preset) => (
                  <button
                    key={preset.value}
                    type="button"
                    className={`pill-btn ${
                      draft.auto_stop_after_disconnect_mins === preset.value
                        ? "active"
                        : ""
                    }`}
                    onClick={() =>
                      setDraft((prev) => ({
                        ...prev,
                        auto_stop_after_disconnect_mins: preset.value,
                      }))
                    }
                  >
                    {preset.label}
                  </button>
                ))}
              </div>
            </div>
          </div>
        </section>
      </div>

      <div className="save-bar">
        <span className={isDirty ? "dirty-indicator" : "muted-xs"}>
          {isDirty
            ? "Existem alterações não salvas."
            : "Todas as configurações estão sincronizadas com o host."}
        </span>
        <div className="summary-actions">
          <button
            type="button"
            className="btn btn-ghost"
            disabled={!isDirty || saving}
            onClick={() => setDraft(snapshotToDraft(snapshot))}
          >
            Descartar
          </button>
          <button
            type="submit"
            className="btn btn-primary"
            disabled={!isDirty || saving}
          >
            {saving ? "Salvando..." : "Salvar Configurações"}
          </button>
        </div>
      </div>
    </form>
  );
}
