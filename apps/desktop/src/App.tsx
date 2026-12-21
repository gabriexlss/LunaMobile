import { useCallback, useEffect, useState } from "react";
import { AppsTab } from "./components/AppsTab";
import { DashboardTab } from "./components/DashboardTab";
import { EnvironmentTab } from "./components/EnvironmentTab";
import {
  CpuIcon,
  LunaLogo,
  PackageIcon,
  QrCodeIcon,
  ShieldCheckIcon,
  SlidersIcon,
} from "./components/Icons";
import { PairingTab } from "./components/PairingTab";
import { SettingsTab } from "./components/SettingsTab";
import {
  generatePairingPin,
  getDashboardSnapshot,
  getNetworkAddresses,
  installApkPackage,
  isTauriRuntime,
  listInstalledApps,
  provisionDependency,
  restartAndroidVm,
  runPreflightCheck,
  startAndroidVm,
  stopAndroidVm,
  updateVmSettings,
} from "./ipc";
import type {
  ActivityLogEntry,
  DependencyId,
  DependencyStatusItem,
  HostDashboardSnapshot,
  InstalledAndroidApp,
  NavTabId,
  NetworkAddresses,
  PairingChallenge,
  PreflightReport,
  ProvisionProgress,
  UpdateVmSettingsInput,
} from "./types";

const NAV_ITEMS: Array<{
  id: NavTabId;
  label: string;
  title: string;
  subtitle: string;
}> = [
  {
    id: "dashboard",
    label: "Máquina Android",
    title: "Máquina Android",
    subtitle: "Controle do container isolado, GPU/encoder e portas de transmissão",
  },
  {
    id: "environment",
    label: "Ambiente & Dependências",
    title: "Ambiente & Dependências",
    subtitle: "Diagnóstico obrigatório (IddCx, MuMu 12, scrcpy-server v5.1, GPU e Firewall)",
  },
  {
    id: "settings",
    label: "Configurações",
    title: "Configurações da Máquina",
    subtitle: "Recursos de hardware, display virtual, áudio local e auto-stop",
  },
  {
    id: "apps",
    label: "Jogos & APKs",
    title: "Jogos & APKs",
    subtitle: "Pacotes instalados no Android e instalação direta de arquivos .apk",
  },
  {
    id: "pairing",
    label: "Pareamento & Rede",
    title: "Pareamento & Rede",
    subtitle: "PIN de 6 dígitos, QR Code TOFU, LAN/Tailscale e dispositivos autorizados",
  },
];

function formatTimeNow(): string {
  return new Date().toLocaleTimeString("pt-BR", {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

function getErrorMessage(err: unknown): string {
  if (err instanceof Error) return err.message;
  return String(err);
}

function renderNavIcon(id: NavTabId) {
  switch (id) {
    case "dashboard":
      return <CpuIcon className="icon-sm" />;
    case "environment":
      return <ShieldCheckIcon className="icon-sm" />;
    case "settings":
      return <SlidersIcon className="icon-sm" />;
    case "apps":
      return <PackageIcon className="icon-sm" />;
    case "pairing":
      return <QrCodeIcon className="icon-sm" />;
  }
}

export default function App() {
  const [activeTab, setActiveTab] = useState<NavTabId>("dashboard");
  const [snapshot, setSnapshot] = useState<HostDashboardSnapshot | null>(null);
  const [preflight, setPreflight] = useState<PreflightReport | null>(null);
  const [networkAddresses, setNetworkAddresses] = useState<NetworkAddresses | null>(null);
  const [apps, setApps] = useState<InstalledAndroidApp[]>([]);
  const [pairing, setPairing] = useState<PairingChallenge | null>(null);

  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [checkingEnv, setCheckingEnv] = useState(false);
  const [detectingNetwork, setDetectingNetwork] = useState(false);
  const [installingIds, setInstallingIds] = useState<DependencyId[]>([]);
  const [provisionProgress, setProvisionProgress] = useState<ProvisionProgress | null>(null);
  const [savingSettings, setSavingSettings] = useState(false);
  const [loadingApps, setLoadingApps] = useState(false);
  const [installingApk, setInstallingApk] = useState(false);
  const [generatingPin, setGeneratingPin] = useState(false);

  const [errorBanner, setErrorBanner] = useState<string | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const [logs, setLogs] = useState<ActivityLogEntry[]>([]);

  const tauriMode = isTauriRuntime();

  const appendLog = useCallback(
    (level: ActivityLogEntry["level"], message: string) => {
      setLogs((prev) => [
        {
          id: `${Date.now()}-${Math.random().toString(16).slice(2, 7)}`,
          timestamp: formatTimeNow(),
          level,
          message,
        },
        ...prev.slice(0, 39),
      ]);
    },
    []
  );

  const showToast = useCallback((message: string) => {
    setToast(message);
    window.setTimeout(() => {
      setToast((current) => (current === message ? null : current));
    }, 2600);
  }, []);

  const refreshEnvironment = useCallback(async () => {
    setCheckingEnv(true);
    setErrorBanner(null);
    try {
      const report = await runPreflightCheck();
      setPreflight(report);
      appendLog(
        report.all_mandatory_ready ? "ok" : "warn",
        report.all_mandatory_ready
          ? "Verificação concluída: todas as dependências obrigatórias estão prontas."
          : "Verificação concluída: há dependências obrigatórias pendentes."
      );
    } catch (err) {
      const msg = getErrorMessage(err);
      setErrorBanner(msg);
      appendLog("error", `Falha no diagnóstico do ambiente: ${msg}`);
    } finally {
      setCheckingEnv(false);
    }
  }, [appendLog]);

  const refreshNetwork = useCallback(async () => {
    setDetectingNetwork(true);
    try {
      const addrs = await getNetworkAddresses();
      setNetworkAddresses(addrs);
      appendLog(
        "info",
        `Rede detectada — LAN: ${addrs.lan_ip ?? "n/d"}, Tailscale: ${addrs.tailscale_ip ?? "n/d"}.`
      );
    } catch (err) {
      const msg = getErrorMessage(err);
      setErrorBanner(msg);
      appendLog("error", `Falha ao detectar IPs locais: ${msg}`);
    } finally {
      setDetectingNetwork(false);
    }
  }, [appendLog]);

  const refreshApps = useCallback(async () => {
    setLoadingApps(true);
    try {
      const list = await listInstalledApps();
      setApps(list);
    } catch (err) {
      setErrorBanner(getErrorMessage(err));
    } finally {
      setLoadingApps(false);
    }
  }, []);

  useEffect(() => {
    let active = true;
    (async () => {
      try {
        const [snap, report, installedApps, detectedNet] = await Promise.all([
          getDashboardSnapshot(),
          runPreflightCheck(),
          listInstalledApps(),
          getNetworkAddresses(),
        ]);
        if (!active) return;
        setSnapshot(snap);
        setPreflight(report);
        setApps(installedApps);
        setNetworkAddresses(detectedNet);
        appendLog(
          "info",
          `Host inicializado (${tauriMode ? "Tauri v2 IPC" : "Preview Mock"}). Encoder: ${snap.gpu_encoder}.`
        );
      } catch (err) {
        if (!active) return;
        setErrorBanner(getErrorMessage(err));
      }
    })();
    return () => {
      active = false;
    };
  }, [appendLog, tauriMode]);

  const handleStart = async () => {
    setBusyAction("start");
    setErrorBanner(null);
    try {
      const next = await startAndroidVm();
      setSnapshot(next);
      appendLog("ok", "Máquina Android iniciada no Monitor Virtual IddCx.");
      showToast("Máquina Android iniciada.");
    } catch (err) {
      const msg = getErrorMessage(err);
      setErrorBanner(msg);
      appendLog("error", `Erro ao iniciar VM: ${msg}`);
    } finally {
      setBusyAction(null);
    }
  };

  const handleRestart = async () => {
    setBusyAction("restart");
    setErrorBanner(null);
    try {
      const next = await restartAndroidVm();
      setSnapshot(next);
      appendLog("ok", "Máquina Android reiniciada com sucesso.");
      showToast("Máquina reiniciada.");
    } catch (err) {
      const msg = getErrorMessage(err);
      setErrorBanner(msg);
      appendLog("error", `Erro ao reiniciar VM: ${msg}`);
    } finally {
      setBusyAction(null);
    }
  };

  const handleStop = async () => {
    setBusyAction("stop");
    setErrorBanner(null);
    try {
      const next = await stopAndroidVm();
      setSnapshot(next);
      appendLog("info", "Máquina Android encerrada. Recursos liberados.");
      showToast("Máquina parada.");
    } catch (err) {
      const msg = getErrorMessage(err);
      setErrorBanner(msg);
      appendLog("error", `Erro ao parar VM: ${msg}`);
    } finally {
      setBusyAction(null);
    }
  };

  const handleProvision = async (id: DependencyId) => {
    setInstallingIds((prev) => (prev.includes(id) ? prev : [...prev, id]));
    setErrorBanner(null);
    try {
      const updatedItem = await provisionDependency(id);
      setPreflight((prev) => {
        if (!prev) return prev;
        const items = prev.items.map((item) =>
          item.id === updatedItem.id ? updatedItem : item
        );
        return {
          all_mandatory_ready: items
            .filter((i) => i.mandatory)
            .every((i) => i.status === "ready"),
          items,
        };
      });
      appendLog("ok", `Configurado automaticamente: ${updatedItem.display_name}.`);
      showToast(`${updatedItem.display_name} pronto.`);
    } catch (err) {
      const msg = getErrorMessage(err);
      setErrorBanner(msg);
      appendLog("error", `Falha ao configurar ${id}: ${msg}`);
    } finally {
      setInstallingIds((prev) => prev.filter((item) => item !== id));
    }
  };

  const runBatchProvision = async (targets: DependencyStatusItem[]) => {
    if (targets.length === 0) return;
    try {
      for (let i = 0; i < targets.length; i += 1) {
        const item = targets[i];
        setProvisionProgress({
          current: i + 1,
          total: targets.length,
          activeName: item.display_name,
        });
        await handleProvision(item.id);
      }
    } finally {
      setProvisionProgress(null);
    }
  };

  const handleProvisionAllPending = async () => {
    if (!preflight) return;
    const pending = preflight.items.filter(
      (i) => i.can_auto_install && i.status !== "ready"
    );
    await runBatchProvision(pending);
  };

  const handleProvisionAllMandatory = async () => {
    if (!preflight) return;
    const pending = preflight.items.filter(
      (i) => i.mandatory && i.can_auto_install && i.status !== "ready"
    );
    await runBatchProvision(pending);
  };

  const handleSaveSettings = async (settings: UpdateVmSettingsInput) => {
    setSavingSettings(true);
    setErrorBanner(null);
    try {
      const next = await updateVmSettings(settings);
      setSnapshot(next);
      appendLog(
        "ok",
        `Perfil atualizado: ${next.profile.cpu_cores} vCPUs, ${next.profile.memory_mb} MB, ${next.profile.width}×${next.profile.height}@${next.profile.max_fps} Hz.`
      );
      showToast("Configurações salvas.");
    } catch (err) {
      const msg = getErrorMessage(err);
      setErrorBanner(msg);
      appendLog("error", `Erro ao salvar configurações: ${msg}`);
    } finally {
      setSavingSettings(false);
    }
  };

  const handleInstallApk = async (apkPath: string) => {
    setInstallingApk(true);
    setErrorBanner(null);
    try {
      const installed = await installApkPackage(apkPath);
      setApps((prev) => [
        installed,
        ...prev.filter((item) => item.package_name !== installed.package_name),
      ]);
      appendLog("ok", `APK instalado: ${installed.app_name} (${installed.package_name}).`);
      showToast(`APK instalado: ${installed.app_name}`);
    } catch (err) {
      const msg = getErrorMessage(err);
      setErrorBanner(msg);
      appendLog("error", `Falha ao instalar APK: ${msg}`);
    } finally {
      setInstallingApk(false);
    }
  };

  const handleGeneratePin = async (lanIp: string, tailscaleIp: string | null) => {
    setGeneratingPin(true);
    setErrorBanner(null);
    try {
      const challenge = await generatePairingPin(lanIp, tailscaleIp);
      setPairing(challenge);
      appendLog("info", `Novo PIN de pareamento gerado (expira em ${challenge.expires_in_secs}s).`);
      showToast("PIN e QR Code gerados.");
    } catch (err) {
      const msg = getErrorMessage(err);
      setErrorBanner(msg);
      appendLog("error", `Erro ao gerar pareamento: ${msg}`);
    } finally {
      setGeneratingPin(false);
    }
  };

  const handleCopy = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text);
      showToast(`${label} copiado.`);
    } catch {
      showToast(`Não foi possível copiar o ${label}.`);
    }
  };

  const pendingMandatoryItems = preflight
    ? preflight.items.filter((i) => i.mandatory && i.status !== "ready")
    : [];
  const pendingMandatoryCount = pendingMandatoryItems.length;

  const activeMeta = NAV_ITEMS.find((item) => item.id === activeTab) ?? NAV_ITEMS[0];

  if (!snapshot) {
    return (
      <div className="loading-screen">
        Carregando LunaMobile Desktop...
      </div>
    );
  }

  return (
    <div className="app-shell">
      <aside className="sidebar" aria-label="Navegação principal">
        <div className="brand">
          <LunaLogo className="brand-logo" />
          <div>
            <div className="brand-title">LunaMobile</div>
            <div className="brand-sub mono">Desktop Host v0.1</div>
          </div>
        </div>

        <nav className="nav-list">
          {NAV_ITEMS.map((item) => (
            <button
              key={item.id}
              type="button"
              className={`nav-item ${activeTab === item.id ? "active" : ""}`}
              onClick={() => setActiveTab(item.id)}
            >
              {renderNavIcon(item.id)}
              <span className="nav-label">{item.label}</span>
              {item.id === "environment" && pendingMandatoryCount > 0 && (
                <span className="nav-badge mono">{pendingMandatoryCount}</span>
              )}
            </button>
          ))}
        </nav>

        <div className="sidebar-footer">
          <div className="footer-row">
            <span>Bridge</span>
            <span className={`chip ${tauriMode ? "chip-ok" : "chip-accent"}`}>
              {tauriMode ? "Tauri IPC" : "Preview Mock"}
            </span>
          </div>
          <div className="footer-row mono">
            <span>mTLS / UDP</span>
            <span>
              :{snapshot.control_port} / :{snapshot.media_udp_port}
            </span>
          </div>
        </div>
      </aside>

      <main className="main-pane">
        <header className="topbar">
          <div>
            <h1 className="page-title">{activeMeta.title}</h1>
            <p className="page-subtitle">{activeMeta.subtitle}</p>
          </div>
          <div className="topbar-right">
            <span
              className={`chip ${
                snapshot.vm_state === "stopped" ? "chip-neutral" : "chip-ok"
              }`}
            >
              {snapshot.vm_state === "stopped" ? "VM Parada" : "VM Ativa"}
            </span>
            <span className="chip chip-accent mono">
              {snapshot.profile.max_fps} Hz
            </span>
          </div>
        </header>

        <div className="content-scroll">
          {errorBanner && (
            <div className="alert-banner alert-error" style={{ marginBottom: 16 }} role="alert">
              <span>{errorBanner}</span>
              <button
                type="button"
                className="btn btn-ghost btn-sm"
                onClick={() => setErrorBanner(null)}
              >
                Dispensar
              </button>
            </div>
          )}

          {activeTab === "dashboard" && (
            <DashboardTab
              snapshot={snapshot}
              busyAction={busyAction}
              pendingMandatoryItems={pendingMandatoryItems}
              provisionProgress={provisionProgress}
              logs={logs}
              onStart={handleStart}
              onRestart={handleRestart}
              onStop={handleStop}
              onProvisionAllMandatory={handleProvisionAllMandatory}
              onNavigate={setActiveTab}
            />
          )}

          {activeTab === "environment" && (
            <EnvironmentTab
              report={preflight}
              checking={checkingEnv}
              installingIds={installingIds}
              onRefresh={refreshEnvironment}
              onProvision={handleProvision}
              onProvisionAllPending={handleProvisionAllPending}
            />
          )}

          {activeTab === "settings" && (
            <SettingsTab
              snapshot={snapshot}
              saving={savingSettings}
              onSave={handleSaveSettings}
            />
          )}

          {activeTab === "apps" && (
            <AppsTab
              apps={apps}
              loading={loadingApps}
              installing={installingApk}
              onRefresh={refreshApps}
              onInstallApk={handleInstallApk}
            />
          )}

          {activeTab === "pairing" && (
            <PairingTab
              snapshot={snapshot}
              networkAddresses={networkAddresses}
              detectingNetwork={detectingNetwork}
              challenge={pairing}
              generating={generatingPin}
              onDetectNetwork={refreshNetwork}
              onGenerate={handleGeneratePin}
              onCopy={handleCopy}
            />
          )}
        </div>
      </main>

      {toast && (
        <div className="toast" role="status" aria-live="polite">
          {toast}
        </div>
      )}
    </div>
  );
}
