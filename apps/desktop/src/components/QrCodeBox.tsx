import { useEffect, useState } from "react";
import QRCode from "qrcode";

interface QrCodeBoxProps {
  payload: string;
}

export function QrCodeBox({ payload }: QrCodeBoxProps) {
  const [dataUrl, setDataUrl] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    QRCode.toDataURL(payload, {
      errorCorrectionLevel: "M",
      margin: 2,
      width: 204,
      color: {
        dark: "#0b101b",
        light: "#ffffff",
      },
    })
      .then((url) => {
        if (!cancelled) {
          setDataUrl(url);
          setError(null);
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : "Falha ao gerar QR Code");
          setDataUrl(null);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [payload]);

  if (error) {
    return <div className="qr-fallback">{error}</div>;
  }

  if (!dataUrl) {
    return <div className="qr-fallback">Gerando QR Code...</div>;
  }

  return (
    <div className="qr-frame">
      <img
        src={dataUrl}
        alt="QR Code de pareamento LunaMobile"
        width={184}
        height={184}
      />
    </div>
  );
}
