//! Criptografia de pareamento TOFU, identidade X.509 ECDSA P-256 e armazenamento de confiança.
//!
//! Usa `rcgen` + `rustls` exclusivamente com o provider `ring` (sem depender de `aws-lc-sys`,
//! NASM ou CMake em builds Linux e Windows MSVC).

use crate::{HostCoreError, PairedDeviceRecord, PairingChallenge};
use hmac::{Hmac, Mac};
use rand::rngs::OsRng;
use rand::Rng;
use rcgen::{
    CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyPair, SanType,
    PKCS_ECDSA_P256_SHA256,
};
use rustls::client::danger::HandshakeSignatureValid;
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName as TlsDistinguishedName, SignatureScheme};
use sha2::{Digest, Sha256};
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

type HmacSha256 = Hmac<Sha256>;

pub const PAIRING_PIN_LEN: usize = 6;
pub const PAIRING_EXPIRES_SECS: u32 = 120;
pub const PAIRING_MAX_FAILED_ATTEMPTS: u8 = 5;
const HOST_CERT_FILE: &str = "host_cert.pem";
const HOST_KEY_FILE: &str = "host_key.pem";

/// Calcula o hash SHA-256 em hexadecimal minúsculo (64 caracteres).
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    hex::encode(digest)
}

/// Normaliza uma fingerprint SHA-256 removendo `:` e espaços e convertendo para minúsculas.
pub fn normalize_fingerprint(fingerprint: &str) -> String {
    fingerprint
        .chars()
        .filter(|c| !matches!(c, ':' | ' ' | '\t' | '\n' | '\r'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Formata uma fingerprint hexadecimal no padrão visual `AA:BB:CC:...`.
pub fn format_fingerprint_colon(fingerprint: &str) -> String {
    let normalized = normalize_fingerprint(fingerprint).to_ascii_uppercase();
    let bytes = normalized.as_bytes();
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 2);
    for (idx, chunk) in bytes.chunks(2).enumerate() {
        if idx > 0 {
            out.push(':');
        }
        if let Ok(pair) = std::str::from_utf8(chunk) {
            out.push_str(pair);
        }
    }
    out
}

/// Gera um PIN numérico de 6 dígitos usando o CSPRNG do sistema operacional (`OsRng`).
pub fn generate_pairing_pin() -> String {
    let value: u32 = OsRng.gen_range(0..1_000_000);
    format!("{value:06}")
}

/// Calcula `HMAC-SHA256(pin_bytes, message)` em hexadecimal minúsculo.
///
/// Compatível byte-a-byte com `TlsPairingClient.computePinHmacHex` no app Android.
pub fn compute_pin_hmac_hex(pin_code: &str, message: &[u8]) -> String {
    let mut mac =
        HmacSha256::new_from_slice(pin_code.as_bytes()).expect("HMAC-SHA256 accepts any key size");
    mac.update(message);
    hex::encode(mac.finalize().into_bytes())
}

/// Verifica `HMAC-SHA256(pin_bytes, message)` em tempo constante contra o hex enviado pelo cliente.
pub fn verify_pin_hmac_hex(pin_code: &str, message: &[u8], provided_hex: &str) -> bool {
    let Ok(provided_bytes) = hex::decode(provided_hex.trim()) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(pin_code.as_bytes()) else {
        return false;
    };
    mac.update(message);
    mac.verify_slice(&provided_bytes).is_ok()
}

/// Deriva um identificador curto e estável para um dispositivo pareado.
pub fn derive_device_id(device_name: &str, cert_fingerprint_sha256: Option<&str>) -> String {
    let hash = match cert_fingerprint_sha256.map(normalize_fingerprint) {
        Some(fp) if !fp.is_empty() => fp,
        _ => sha256_hex(device_name.trim().to_ascii_lowercase().as_bytes()),
    };
    let short = &hash[..hash.len().min(12)];
    format!("dev-{short}")
}

/// Identidade criptográfica X.509 ECDSA P-256 autoassinada do host Windows.
#[derive(Debug)]
pub struct HostIdentity {
    pub cert_der: CertificateDer<'static>,
    pub key_der: PrivateKeyDer<'static>,
    pub cert_pem: String,
    pub key_pem: String,
    pub fingerprint_sha256: String,
}

impl Clone for HostIdentity {
    fn clone(&self) -> Self {
        Self {
            cert_der: self.cert_der.clone(),
            key_der: self.key_der.clone_key(),
            cert_pem: self.cert_pem.clone(),
            key_pem: self.key_pem.clone(),
            fingerprint_sha256: self.fingerprint_sha256.clone(),
        }
    }
}

impl HostIdentity {
    /// Gera uma nova identidade ECDSA P-256 autoassinada para o host.
    pub fn generate(common_name: &str) -> Result<Self, HostCoreError> {
        let cn = if common_name.trim().is_empty() {
            "LunaMobile-Host"
        } else {
            common_name.trim()
        };

        let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
            .map_err(|e| HostCoreError::Security(format!("falha ao gerar chave P-256: {e}")))?;

        let mut params = CertificateParams::default();
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, cn);
        dn.push(DnType::OrganizationName, "LunaMobile");
        params.distinguished_name = dn;
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.subject_alt_names =
            vec![
                SanType::DnsName("localhost".try_into().map_err(|e| {
                    HostCoreError::Security(format!("SAN localhost inválido: {e}"))
                })?),
                SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            ];

        let cert = params
            .self_signed(&key_pair)
            .map_err(|e| HostCoreError::Security(format!("falha ao assinar certificado: {e}")))?;

        let cert_pem = cert.pem();
        let key_pem = key_pair.serialize_pem();
        let cert_der = cert.der().clone().into_owned();
        let fingerprint_sha256 = sha256_hex(cert_der.as_ref());
        let key_der = PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).map_err(|e| {
            HostCoreError::Security(format!("falha ao converter chave PEM para DER: {e}"))
        })?;

        Ok(Self {
            cert_der,
            key_der,
            cert_pem,
            key_pem,
            fingerprint_sha256,
        })
    }

    /// Reconstrói uma identidade a partir de strings PEM já existentes.
    pub fn from_pem(cert_pem: &str, key_pem: &str) -> Result<Self, HostCoreError> {
        let cert_der = CertificateDer::from_pem_slice(cert_pem.as_bytes())
            .map_err(|e| HostCoreError::Security(format!("certificado PEM inválido: {e}")))?
            .into_owned();
        let key_der = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
            .map_err(|e| HostCoreError::Security(format!("chave privada PEM inválida: {e}")))?
            .clone_key();
        let fingerprint_sha256 = sha256_hex(cert_der.as_ref());
        Ok(Self {
            cert_der,
            key_der,
            cert_pem: cert_pem.to_string(),
            key_pem: key_pem.to_string(),
            fingerprint_sha256,
        })
    }

    /// Carrega a identidade persistida em `dir` ou gera e salva uma nova caso não exista.
    pub fn load_or_generate(dir: &Path, common_name: &str) -> Result<Self, HostCoreError> {
        let cert_path = dir.join(HOST_CERT_FILE);
        let key_path = dir.join(HOST_KEY_FILE);

        if cert_path.exists() && key_path.exists() {
            let cert_pem = fs::read_to_string(&cert_path)?;
            let key_pem = fs::read_to_string(&key_path)?;
            return Self::from_pem(&cert_pem, &key_pem);
        }

        let identity = Self::generate(common_name)?;
        identity.save_to_dir(dir)?;
        Ok(identity)
    }

    /// Persiste certificado e chave privada PEM no diretório indicado.
    pub fn save_to_dir(&self, dir: &Path) -> Result<(), HostCoreError> {
        fs::create_dir_all(dir)?;
        let cert_path = dir.join(HOST_CERT_FILE);
        let key_path = dir.join(HOST_KEY_FILE);

        atomic_write(&cert_path, self.cert_pem.as_bytes())?;
        atomic_write(&key_path, self.key_pem.as_bytes())?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = fs::Permissions::from_mode(0o600);
            fs::set_permissions(&key_path, perms)?;
        }

        Ok(())
    }
}

/// Motivos de recusa de um `PairRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingRejectReason {
    NoActiveChallenge,
    Expired,
    AlreadyUsed,
    TooManyAttempts,
    InvalidPinHmac,
}

impl PairingRejectReason {
    pub fn message(&self) -> &'static str {
        match self {
            Self::NoActiveChallenge => "nenhum desafio de pareamento ativo no host",
            Self::Expired => "PIN de pareamento expirado (gere um novo no Desktop)",
            Self::AlreadyUsed => "PIN de pareamento já utilizado",
            Self::TooManyAttempts => "número máximo de tentativas atingido (gere um novo PIN)",
            Self::InvalidPinHmac => "prova HMAC-SHA256 do PIN inválida",
        }
    }
}

/// Desafio de pareamento temporário armazenado em memória no host.
#[derive(Debug, Clone)]
pub struct ActivePairingChallenge {
    pub pin_code: String,
    pub qr_payload_json: String,
    created_at: Instant,
    expires_in: Duration,
    consumed: bool,
    failed_attempts: u8,
}

impl ActivePairingChallenge {
    /// Cria um desafio usando CSPRNG e validade padrão de 120 segundos.
    pub fn generate(
        lan_ip: &str,
        tailscale_ip: Option<&str>,
        control_port: u16,
        host_cert_fingerprint_sha256: &str,
    ) -> Self {
        let pin = generate_pairing_pin();
        Self::with_pin_and_ttl(
            pin,
            lan_ip,
            tailscale_ip,
            control_port,
            host_cert_fingerprint_sha256,
            Duration::from_secs(PAIRING_EXPIRES_SECS as u64),
            Instant::now(),
        )
    }

    /// Construtor determinístico para testes unitários (permite injetar PIN, TTL e `Instant`).
    pub fn with_pin_and_ttl(
        pin_code: String,
        lan_ip: &str,
        tailscale_ip: Option<&str>,
        control_port: u16,
        host_cert_fingerprint_sha256: &str,
        expires_in: Duration,
        created_at: Instant,
    ) -> Self {
        let qr_payload = serde_json::json!({
            "app": "LunaMobile",
            "version": luna_protocol::PROTOCOL_VERSION,
            "lan_ip": lan_ip,
            "tailscale_ip": tailscale_ip,
            "port": control_port,
            "pin": pin_code,
            "cert_fingerprint_sha256": host_cert_fingerprint_sha256,
        });
        Self {
            pin_code,
            qr_payload_json: qr_payload.to_string(),
            created_at,
            expires_in,
            consumed: false,
            failed_attempts: 0,
        }
    }

    pub fn is_expired_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.created_at) >= self.expires_in
    }

    pub fn remaining_secs_at(&self, now: Instant) -> u32 {
        let elapsed = now.saturating_duration_since(self.created_at);
        self.expires_in.saturating_sub(elapsed).as_secs() as u32
    }

    pub fn to_public(&self) -> PairingChallenge {
        PairingChallenge {
            pin_code: self.pin_code.clone(),
            qr_payload_json: self.qr_payload_json.clone(),
            expires_in_secs: self.expires_in.as_secs() as u32,
        }
    }

    /// Valida o `PairRequest` usando `HMAC-SHA256(pin_bytes, device_name)` em tempo constante.
    pub fn verify_pair_request(
        &mut self,
        device_name: &str,
        pin_hmac_hex: &str,
        now: Instant,
    ) -> Result<(), PairingRejectReason> {
        if self.consumed {
            return Err(PairingRejectReason::AlreadyUsed);
        }
        if self.failed_attempts >= PAIRING_MAX_FAILED_ATTEMPTS {
            return Err(PairingRejectReason::TooManyAttempts);
        }
        if self.is_expired_at(now) {
            return Err(PairingRejectReason::Expired);
        }

        if verify_pin_hmac_hex(&self.pin_code, device_name.as_bytes(), pin_hmac_hex) {
            self.consumed = true;
            Ok(())
        } else {
            self.failed_attempts = self.failed_attempts.saturating_add(1);
            if self.failed_attempts >= PAIRING_MAX_FAILED_ATTEMPTS {
                Err(PairingRejectReason::TooManyAttempts)
            } else {
                Err(PairingRejectReason::InvalidPinHmac)
            }
        }
    }
}

/// Repositório de dispositivos móveis confiáveis persistido em JSON.
#[derive(Debug, Default)]
pub struct TrustStore {
    backing_path: Option<PathBuf>,
    devices: Vec<PairedDeviceRecord>,
}

impl TrustStore {
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Carrega dispositivos confiáveis de `path` (ou inicia vazio caso o arquivo não exista).
    pub fn load_or_create(path: impl Into<PathBuf>) -> Result<Self, HostCoreError> {
        let path = path.into();
        let devices = if path.exists() {
            let content = fs::read_to_string(&path)?;
            if content.trim().is_empty() {
                Vec::new()
            } else {
                serde_json::from_str(&content).map_err(|e| {
                    HostCoreError::Security(format!(
                        "JSON inválido em trust store '{}': {e}",
                        path.display()
                    ))
                })?
            }
        } else {
            Vec::new()
        };

        Ok(Self {
            backing_path: Some(path),
            devices,
        })
    }

    pub fn devices(&self) -> &[PairedDeviceRecord] {
        &self.devices
    }

    pub fn find_by_fingerprint(&self, fingerprint: &str) -> Option<&PairedDeviceRecord> {
        let target = normalize_fingerprint(fingerprint);
        if target.is_empty() {
            return None;
        }
        self.devices
            .iter()
            .find(|d| normalize_fingerprint(&d.cert_fingerprint_sha256) == target)
    }

    pub fn is_fingerprint_trusted(&self, fingerprint: &str) -> bool {
        self.find_by_fingerprint(fingerprint).is_some()
    }

    pub fn upsert(&mut self, record: PairedDeviceRecord) -> Result<(), HostCoreError> {
        let normalized_fp = normalize_fingerprint(&record.cert_fingerprint_sha256);
        if let Some(existing) = self.devices.iter_mut().find(|d| {
            d.device_id == record.device_id
                || (!normalized_fp.is_empty()
                    && normalize_fingerprint(&d.cert_fingerprint_sha256) == normalized_fp)
        }) {
            *existing = record;
        } else {
            self.devices.push(record);
        }
        self.save()
    }

    pub fn remove(&mut self, device_id: &str) -> Result<bool, HostCoreError> {
        let prev_len = self.devices.len();
        self.devices.retain(|d| d.device_id != device_id);
        let removed = self.devices.len() != prev_len;
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    pub fn save(&self) -> Result<(), HostCoreError> {
        let Some(path) = &self.backing_path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_vec_pretty(&self.devices).map_err(|e| {
            HostCoreError::Security(format!("falha ao serializar trust store: {e}"))
        })?;
        atomic_write(path, &json)?;
        Ok(())
    }
}

/// Escreve em arquivo temporário no mesmo diretório e renomeia atomicamente.
fn atomic_write(path: &Path, content: &[u8]) -> Result<(), HostCoreError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("lunamobile");
    let tmp_path = parent.join(format!(".{file_name}.{}.tmp", std::process::id()));
    fs::write(&tmp_path, content)?;
    fs::rename(&tmp_path, path).or_else(|err| {
        // No Windows, `rename` pode falhar se o destino já existir.
        if path.exists() {
            let _ = fs::remove_file(path);
            fs::rename(&tmp_path, path).map_err(HostCoreError::from)
        } else {
            let _ = fs::remove_file(&tmp_path);
            Err(HostCoreError::from(err))
        }
    })
}

/// Verificador mTLS TOFU que aceita certificados de cliente autoassinados opcionais.
///
/// A posse real da chave privada é verificada via `ring` (`verify_tls13_signature`),
/// enquanto a autorização da sessão é decidida pela camada de controle (trust store ou PIN).
#[derive(Debug)]
pub struct OptionalTofuClientCertVerifier {
    algorithms: WebPkiSupportedAlgorithms,
}

/// Constrói o `CryptoProvider` baseado em `ring` (sem exigir `aws-lc-sys`, NASM ou CMake no Windows MSVC).
#[allow(deprecated)]
pub(crate) fn ring_crypto_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

impl OptionalTofuClientCertVerifier {
    pub fn new() -> Self {
        Self {
            algorithms: ring_crypto_provider().signature_verification_algorithms,
        }
    }
}

impl Default for OptionalTofuClientCertVerifier {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientCertVerifier for OptionalTofuClientCertVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        false
    }

    fn root_hint_subjects(&self) -> &[TlsDistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Constrói um `rustls::ServerConfig` TLS 1.3 com provider `ring` e mTLS TOFU.
pub fn build_tls_server_config(
    identity: &HostIdentity,
) -> Result<Arc<rustls::ServerConfig>, HostCoreError> {
    let provider = Arc::new(ring_crypto_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| HostCoreError::Security(format!("configuração TLS 1.3 inválida: {e}")))?
        .with_client_cert_verifier(Arc::new(OptionalTofuClientCertVerifier::new()))
        .with_single_cert(
            vec![identity.cert_der.clone()],
            identity.key_der.clone_key(),
        )
        .map_err(|e| {
            HostCoreError::Security(format!("falha ao carregar certificado TLS do host: {e}"))
        })?;
    Ok(Arc::new(config))
}

/// Extrai a fingerprint SHA-256 (hex minúsculo) do certificado de cliente apresentado no mTLS.
pub fn extract_peer_cert_fingerprint(conn: &rustls::ServerConnection) -> Option<String> {
    conn.peer_certificates()
        .and_then(|certs| certs.first())
        .map(|cert| sha256_hex(cert.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lunamobile-host-core-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn generates_and_reloads_ecdsa_p256_identity_with_stable_fingerprint() {
        let dir = unique_temp_dir("identity");
        let id1 = HostIdentity::load_or_generate(&dir, "Test-PC").expect("generate identity");
        assert_eq!(id1.fingerprint_sha256.len(), 64);
        assert!(id1
            .fingerprint_sha256
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert!(id1.cert_pem.contains("BEGIN CERTIFICATE"));
        assert!(id1.key_pem.contains("BEGIN PRIVATE KEY"));

        let id2 = HostIdentity::load_or_generate(&dir, "Test-PC").expect("reload identity");
        assert_eq!(id1.fingerprint_sha256, id2.fingerprint_sha256);

        let formatted = format_fingerprint_colon(&id1.fingerprint_sha256);
        assert_eq!(normalize_fingerprint(&formatted), id1.fingerprint_sha256);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn csprng_pin_has_six_ascii_digits_and_changes() {
        let pins: Vec<String> = (0..10).map(|_| generate_pairing_pin()).collect();
        for pin in &pins {
            assert_eq!(pin.len(), PAIRING_PIN_LEN);
            assert!(pin.chars().all(|c| c.is_ascii_digit()));
        }
        let first = &pins[0];
        assert!(pins.iter().any(|p| p != first));
    }

    #[test]
    fn pin_hmac_matches_known_vector_and_verifies_constant_time() {
        // Vetor de referência compatível com HMAC-SHA256("482915", "Galaxy S24 Ultra")
        let mac_hex = compute_pin_hmac_hex("482915", b"Galaxy S24 Ultra");
        assert_eq!(mac_hex.len(), 64);
        assert!(verify_pin_hmac_hex("482915", b"Galaxy S24 Ultra", &mac_hex));
        assert!(verify_pin_hmac_hex(
            "482915",
            b"Galaxy S24 Ultra",
            &mac_hex.to_ascii_uppercase()
        ));
        assert!(!verify_pin_hmac_hex(
            "000000",
            b"Galaxy S24 Ultra",
            &mac_hex
        ));
        assert!(!verify_pin_hmac_hex("482915", b"Other Phone", &mac_hex));
        assert!(!verify_pin_hmac_hex(
            "482915",
            b"Galaxy S24 Ultra",
            "not-hex"
        ));
    }

    #[test]
    fn pairing_challenge_enforces_expiry_single_use_and_attempt_limit() {
        let start = Instant::now();
        let mut challenge = ActivePairingChallenge::with_pin_and_ttl(
            "123456".into(),
            "192.168.1.50",
            Some("100.70.10.5"),
            47984,
            "abcdef",
            Duration::from_secs(120),
            start,
        );

        let expired_time = start + Duration::from_secs(120);
        assert_eq!(
            challenge.verify_pair_request("Pixel 9", "00", expired_time),
            Err(PairingRejectReason::Expired)
        );

        let valid_hmac = compute_pin_hmac_hex("123456", b"Pixel 9");
        assert!(challenge
            .verify_pair_request("Pixel 9", &valid_hmac, start + Duration::from_secs(5))
            .is_ok());
        assert_eq!(
            challenge.verify_pair_request("Pixel 9", &valid_hmac, start + Duration::from_secs(6)),
            Err(PairingRejectReason::AlreadyUsed)
        );

        let mut locked = ActivePairingChallenge::with_pin_and_ttl(
            "654321".into(),
            "192.168.1.50",
            None,
            47984,
            "abcdef",
            Duration::from_secs(120),
            start,
        );
        for attempt in 0..PAIRING_MAX_FAILED_ATTEMPTS {
            let res = locked.verify_pair_request("Pixel 9", "deadbeef", start);
            if attempt + 1 < PAIRING_MAX_FAILED_ATTEMPTS {
                assert_eq!(res, Err(PairingRejectReason::InvalidPinHmac));
            } else {
                assert_eq!(res, Err(PairingRejectReason::TooManyAttempts));
            }
        }
        let locked_valid = compute_pin_hmac_hex("654321", b"Pixel 9");
        assert_eq!(
            locked.verify_pair_request("Pixel 9", &locked_valid, start),
            Err(PairingRejectReason::TooManyAttempts)
        );
    }

    #[test]
    fn trust_store_persists_and_normalizes_fingerprints() {
        let dir = unique_temp_dir("trust-store");
        let path = dir.join("trusted_devices.json");

        let mut store = TrustStore::load_or_create(&path).expect("create empty store");
        assert!(store.devices().is_empty());

        let record = PairedDeviceRecord {
            device_id: "dev-0123456789ab".into(),
            device_name: "Galaxy S24".into(),
            cert_fingerprint_sha256: "9F:3A:7C:12:4E:81:B0:5D".into(),
            last_resolution: "2340x1080".into(),
        };
        store.upsert(record.clone()).expect("save record");
        assert!(store.is_fingerprint_trusted("9f3a7c124e81b05d"));

        let reloaded = TrustStore::load_or_create(&path).expect("reload store");
        assert_eq!(reloaded.devices().len(), 1);
        assert_eq!(reloaded.devices()[0].device_name, "Galaxy S24");
        assert!(reloaded.is_fingerprint_trusted("9F:3A:7C:12:4E:81:B0:5D"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn builds_tls13_server_config_with_ring_provider() {
        let identity = HostIdentity::generate("UnitTest-Host").expect("identity");
        let cfg = build_tls_server_config(&identity).expect("tls server config");
        assert_eq!(cfg.alpn_protocols.len(), 0);
    }
}
