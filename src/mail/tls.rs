//! Bridge issues a self-signed CA certificate as its server certificate. WebPKI's
//! normal CA-chain verifier rejects CA certificates used as leaves. For this
//! local endpoint, authenticate the exact configured public certificate instead:
//! verify its name, lifetime, permitted usage and the TLS handshake signature.
//! No OS roots, trust-on-first-use, or verification-disable option is involved.
use std::sync::Arc;

use rustls::{
    CertificateError, DigitallySignedStruct, Error, SignatureScheme,
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        verify_server_name,
    },
    crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::ParsedCertificate,
};
use x509_parser::prelude::{FromDer, X509Certificate};

#[derive(Debug)]
pub(super) struct BridgeCertificate {
    pins: Vec<CertificateDer<'static>>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl BridgeCertificate {
    pub fn from_pem(mut pem: &[u8], max_certificates: usize) -> Result<Arc<Self>, String> {
        let pins = rustls_pemfile::certs(&mut pem)
            .take(max_certificates.saturating_add(1))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "invalid bridge.certificate_file")?;
        if pins.is_empty() || pins.len() > max_certificates {
            return Err(
                "invalid bridge.certificate_file: require at least one certificate within mail.certificate_count".into(),
            );
        }
        for pin in &pins {
            let (remaining, _) = X509Certificate::from_der(pin.as_ref())
                .map_err(|_| "invalid bridge.certificate_file")?;
            if !remaining.is_empty() {
                return Err("invalid bridge.certificate_file".into());
            }
            ParsedCertificate::try_from(pin).map_err(|_| "invalid bridge.certificate_file")?;
        }
        Ok(Arc::new(Self {
            pins,
            algorithms: rustls::crypto::aws_lc_rs::default_provider()
                .signature_verification_algorithms,
        }))
    }
}

impl ServerCertVerifier for BridgeCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if !self
            .pins
            .iter()
            .any(|pin| pin.as_ref() == end_entity.as_ref())
        {
            return Err(Error::InvalidCertificate(CertificateError::UnknownIssuer));
        }
        let cert = ParsedCertificate::try_from(end_entity)?;
        verify_server_name(&cert, server_name)?;
        let (_, cert) = X509Certificate::from_der(end_entity.as_ref())
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?;
        let now = i64::try_from(now.as_secs())
            .map_err(|_| Error::InvalidCertificate(CertificateError::Expired))?;
        if now < cert.validity().not_before.timestamp() {
            return Err(Error::InvalidCertificate(CertificateError::NotValidYet));
        }
        if now > cert.validity().not_after.timestamp() {
            return Err(Error::InvalidCertificate(CertificateError::Expired));
        }
        let bad_extension = || Error::InvalidCertificate(CertificateError::BadEncoding);
        if cert
            .key_usage()
            .map_err(|_| bad_extension())?
            .is_some_and(|usage| !usage.value.digital_signature())
            || cert
                .extended_key_usage()
                .map_err(|_| bad_extension())?
                .is_some_and(|usage| !usage.value.server_auth && !usage.value.any)
        {
            return Err(Error::InvalidCertificate(CertificateError::InvalidPurpose));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(message, cert, dss, &self.algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn certificate() -> rcgen::CertifiedKey<rcgen::KeyPair> {
        let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::DigitalSignature,
            rcgen::KeyUsagePurpose::KeyEncipherment,
            rcgen::KeyUsagePurpose::KeyCertSign,
        ];
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let signing_key = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&signing_key).unwrap();
        rcgen::CertifiedKey { cert, signing_key }
    }
    #[test]
    fn pins_bridge_ca_certificate_and_checks_name_time_and_usage() {
        let cert = certificate();
        let verifier = BridgeCertificate::from_pem(cert.cert.pem().as_bytes(), 1).unwrap();
        let name = ServerName::try_from("127.0.0.1").unwrap();
        verifier
            .verify_server_cert(cert.cert.der(), &[], &name, &[], UnixTime::now())
            .unwrap();
        assert!(
            verifier
                .verify_server_cert(
                    cert.cert.der(),
                    &[],
                    &ServerName::try_from("localhost").unwrap(),
                    &[],
                    UnixTime::now()
                )
                .is_err()
        );
        assert!(
            verifier
                .verify_server_cert(certificate().cert.der(), &[], &name, &[], UnixTime::now())
                .is_err()
        );
        assert!(
            verifier
                .verify_server_cert(
                    cert.cert.der(),
                    &[],
                    &name,
                    &[],
                    UnixTime::since_unix_epoch(std::time::Duration::from_secs(0))
                )
                .is_err()
        );
        assert!(
            verifier
                .verify_server_cert(
                    cert.cert.der(),
                    &[],
                    &name,
                    &[],
                    UnixTime::since_unix_epoch(std::time::Duration::from_secs(100_000_000_000))
                )
                .is_err()
        );
        let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
        let key = rcgen::KeyPair::generate().unwrap();
        let client = params.self_signed(&key).unwrap();
        let verifier = BridgeCertificate::from_pem(client.pem().as_bytes(), 1).unwrap();
        assert!(
            verifier
                .verify_server_cert(client.der(), &[], &name, &[], UnixTime::now())
                .is_err()
        );
    }

    #[test]
    fn configured_pin_count_accepts_the_boundary_and_rejects_excess() {
        let first = certificate();
        let second = certificate();
        let pem = format!("{}{}", first.cert.pem(), second.cert.pem());
        assert!(BridgeCertificate::from_pem(pem.as_bytes(), 1).is_err());
        let verifier = BridgeCertificate::from_pem(pem.as_bytes(), 2).unwrap();
        verifier
            .verify_server_cert(
                second.cert.der(),
                &[],
                &ServerName::try_from("127.0.0.1").unwrap(),
                &[],
                UnixTime::now(),
            )
            .unwrap();
        let limits = crate::mail::MailLimits {
            certificate_count: 0,
            ..Default::default()
        };
        assert!(limits.validate().is_err());
    }
}
