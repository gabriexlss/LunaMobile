import { useEffect, useRef, useState } from "react";
import type {
  HostDashboardSnapshot,
  NetworkAddresses,
  PairingChallenge,
} from "../types";
import { CopyIcon, QrCodeIcon, RefreshIcon, SmartphoneIcon } from "./Icons";
import { QrCodeBox } from "./QrCodeBox";

interface PairingTabProps {
  snapshot: HostDashboardSnapshot;
  networkAddresses: NetworkAddresses | null;
  detectingNetwork: boolean;
  challenge: PairingChallenge | null;
  generating: boolean;
  onDetectNetwork: () => void;
  onGenerate: (lanIp: string, tailscaleIp: string | null) => void;
  onCopy: (text: string, label: string) => void;
}

export function PairingTab({
  snapshot,
  networkAddresses,
  detectingNetwork,
  challenge,
  generating,
  onDetectNetwork,
  onGenerate,
  onCopy,
}: PairingTabProps) {
  const [lanIp, setLanIp] = useState("192.168.1.100");
  const [tailscaleIp, setTailscaleIp] = useState("");
  const [remainingSecs, setRemainingSecs] = useState(0);
  const userEditedLan = useRef(false);
  const userEditedTs = useRef(false);

  // Preenche automaticamente com os IPs detectados sem sobrescrever edições manuais.
  useEffect(() => {
    if (!networkAddresses) return;
    if (!userEditedLan.current && networkAddresses.lan_ip) {
      setLanIp(networkAddresses.lan_ip);
    }
    if (!userEditedTs.current) {
      setTailscaleIp(networkAddresses.tailscale_ip ?? "");
    }
  }, [networkAddresses]);

  useEffect(() => {
    if (!challenge) {
      setRemainingSecs(0);
      return;
    }
    setRemainingSecs(challenge.expires_in_secs);
    const timer = window.setInterval(() => {
      setRemainingSecs((prev) => (prev > 0 ? prev - 1 : 0));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [challenge]);

  const handleRedetect = () => {
    userEditedLan.current = false;
    userEditedTs.current = false;
    onDetectNetwork();
  };

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    const ts = tailscaleIp.trim();
    onGenerate(lanIp.trim(), ts.length > 0 ? ts : null);
  };

  const formattedPin = challenge
    ? `${challenge.pin_code.slice(0, 3)} ${challenge.pin_code.slice(3)}`
    : "--- ---";

  return (
    <div className="stack-lg">
      <div className="pairing-grid">
        <section className="card">
          <div className="card-header">
            <div>
              <h3 className="card-title">Endereços de Rede</h3>
              <p className="muted-xs">
                IPs detectados automaticamente pelo host para Wi-Fi local (LAN) ou acesso remoto 4G/5G (Tailscale).
              </p>
            </div>
            <button
              type="button"
              className="btn btn-ghost btn-sm"
              disabled={detectingNetwork}
              onClick={handleRedetect}
            >
              <RefreshIcon className={`icon-xs ${detectingNetwork ? "spin" : ""}`} />
              {detectingNetwork ? "Detectando..." : "Detectar IPs"}
            </button>
          </div>

          <form className="stack-md" onSubmit={handleSubmit}>
            <div className="form-group">
              <div className="label-row">
                <label htmlFor="lan-ip">IP LAN (Wi-Fi Local)</label>
                {networkAddresses?.lan_ip && (
                  <span className="chip chip-ok">Auto-detectado</span>
                )}
              </div>
              <input
                id="lan-ip"
                type="text"
                className="input mono"
                value={lanIp}
                onChange={(e) => {
                  userEditedLan.current = true;
                  setLanIp(e.target.value);
                }}
                placeholder="192.168.1.100"
                required
              />
            </div>

            <div className="form-group">
              <div className="label-row">
                <label htmlFor="tailscale-ip">IP Tailscale (Opcional — 100.64.0.0/10)</label>
                {networkAddresses?.tailscale_ip ? (
                  <span className="chip chip-accent">Tailscale CGNAT</span>
                ) : (
                  <span className="chip chip-neutral">Não detectado</span>
                )}
              </div>
              <input
                id="tailscale-ip"
                type="text"
                className="input mono"
                value={tailscaleIp}
                onChange={(e) => {
                  userEditedTs.current = true;
                  setTailscaleIp(e.target.value);
                }}
                placeholder="100.x.y.z"
              />
            </div>

            <div className="port-summary">
              <div>
                <span className="muted-xs">Controle mTLS 1.3</span>
                <div className="mono">TCP :{snapshot.control_port}</div>
              </div>
              <div>
                <span className="muted-xs">Mídia AEAD-UDP</span>
                <div className="mono">UDP :{snapshot.media_udp_port}</div>
              </div>
              <div>
                <span className="muted-xs">MTU Máximo</span>
                <div className="mono">1200 B</div>
              </div>
            </div>

            <button
              type="submit"
              className="btn btn-primary"
              disabled={generating || lanIp.trim().length === 0}
            >
              <QrCodeIcon className="icon-sm" />
              {generating ? "Gerando desafio..." : "Gerar PIN & QR Code"}
            </button>
          </form>
        </section>

        <section className="card qr-card">
          <div className="card-header">
            <div>
              <h3 className="card-title">Desafio de Pareamento TOFU</h3>
              <p className="muted-xs">Escaneie no app LunaMobile Android ou digite o PIN de 6 dígitos.</p>
            </div>
            {challenge && (
              <span className={`chip mono ${remainingSecs > 0 ? "chip-ok" : "chip-warn"}`}>
                {remainingSecs > 0 ? `Expira em ${remainingSecs}s` : "Expirado"}
              </span>
            )}
          </div>

          {challenge ? (
            <div className="qr-content">
              <QrCodeBox payload={challenge.qr_payload_json} />
              <div className="pin-panel">
                <span className="metric-label">PIN de 6 dígitos</span>
                <div className="pin-value mono">{formattedPin}</div>
                <div className="summary-actions">
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    onClick={() => onCopy(challenge.pin_code, "PIN")}
                  >
                    <CopyIcon className="icon-xs" />
                    Copiar PIN
                  </button>
                  <button
                    type="button"
                    className="btn btn-ghost btn-sm"
                    onClick={() => onCopy(challenge.qr_payload_json, "Payload QR")}
                  >
                    <CopyIcon className="icon-xs" />
                    Copiar JSON
                  </button>
                </div>
                <pre className="payload-box mono">{challenge.qr_payload_json}</pre>
              </div>
            </div>
          ) : (
            <div className="empty-state compact">
              <QrCodeIcon className="icon-lg muted-icon" />
              <p>Clique em &ldquo;Gerar PIN &amp; QR Code&rdquo; para criar uma sessão de pareamento temporária.</p>
            </div>
          )}
        </section>
      </div>

      <section className="card list-card">
        <div className="card-header pad-header">
          <div>
            <h3 className="card-title">Celulares Pareados</h3>
            <p className="muted-xs">Dispositivos autenticados via certificados ECDSA P-256 (mTLS 1.3).</p>
          </div>
          <span className="chip chip-neutral mono">{snapshot.paired_devices.length}</span>
        </div>

        {snapshot.paired_devices.length === 0 ? (
          <div className="empty-state compact">
            <SmartphoneIcon className="icon-lg muted-icon" />
            <p>Nenhum dispositivo pareado ainda.</p>
          </div>
        ) : (
          <table className="data-table">
            <thead>
              <tr>
                <th>Dispositivo</th>
                <th>Fingerprint SHA-256</th>
                <th>Última Resolução</th>
              </tr>
            </thead>
            <tbody>
              {snapshot.paired_devices.map((dev) => (
                <tr key={dev.device_id}>
                  <td>
                    <div className="app-cell">
                      <SmartphoneIcon className="icon-sm muted-icon" />
                      <strong>{dev.device_name}</strong>
                    </div>
                  </td>
                  <td className="mono muted-xs">{dev.cert_fingerprint_sha256}</td>
                  <td>
                    <span className="chip chip-neutral mono">{dev.last_resolution}</span>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </section>
    </div>
  );
}
