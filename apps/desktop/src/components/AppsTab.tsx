import { useMemo, useRef, useState } from "react";
import type { InstalledAndroidApp } from "../types";
import { PackageIcon, RefreshIcon, UploadIcon } from "./Icons";

interface AppsTabProps {
  apps: InstalledAndroidApp[];
  loading: boolean;
  installing: boolean;
  onRefresh: () => void;
  onInstallApk: (fileName: string) => void;
}

export function AppsTab({
  apps,
  loading,
  installing,
  onRefresh,
  onInstallApk,
}: AppsTabProps) {
  const [query, setQuery] = useState("");
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const filteredApps = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return apps;
    return apps.filter(
      (app) =>
        app.app_name.toLowerCase().includes(q) ||
        app.package_name.toLowerCase().includes(q)
    );
  }, [apps, query]);

  const handleFileChange = (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (file) {
      onInstallApk(file.name);
      e.target.value = "";
    }
  };

  return (
    <div className="stack-lg">
      <section className="card toolbar-card">
        <div className="toolbar-left">
          <input
            type="search"
            className="input search-input"
            placeholder="Filtrar por nome ou package..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            aria-label="Filtrar aplicativos instalados"
          />
          <span className="chip chip-neutral mono">
            {filteredApps.length} {filteredApps.length === 1 ? "pacote" : "pacotes"}
          </span>
        </div>

        <div className="summary-actions">
          <button
            type="button"
            className="btn btn-secondary"
            disabled={loading}
            onClick={onRefresh}
          >
            <RefreshIcon className={`icon-sm ${loading ? "spin" : ""}`} />
            Atualizar Lista
          </button>
          <input
            ref={fileInputRef}
            type="file"
            accept=".apk"
            className="sr-only"
            onChange={handleFileChange}
          />
          <button
            type="button"
            className="btn btn-primary"
            disabled={installing}
            onClick={() => fileInputRef.current?.click()}
          >
            <UploadIcon className="icon-sm" />
            {installing ? "Instalando APK..." : "Instalar .apk"}
          </button>
        </div>
      </section>

      <section className="card list-card">
        {filteredApps.length === 0 ? (
          <div className="empty-state">
            <PackageIcon className="icon-lg muted-icon" />
            <p>Nenhum pacote encontrado para o filtro atual.</p>
          </div>
        ) : (
          <table className="data-table">
            <thead>
              <tr>
                <th>Aplicativo</th>
                <th>Package Name</th>
                <th>Versão</th>
              </tr>
            </thead>
            <tbody>
              {filteredApps.map((app) => (
                <tr key={app.package_name}>
                  <td>
                    <div className="app-cell">
                      <span className="app-avatar" aria-hidden="true">
                        {app.app_name.slice(0, 1).toUpperCase()}
                      </span>
                      <strong>{app.app_name}</strong>
                    </div>
                  </td>
                  <td className="mono muted-sm">{app.package_name}</td>
                  <td>
                    <span className="chip chip-neutral mono">v{app.version}</span>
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
