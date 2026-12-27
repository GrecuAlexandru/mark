//! Shared exclusions for project search, evidence capture and extension
//! discovery. Apply to each relative component before opening the path.
use std::path::Path;

pub(crate) fn sensitive(path: &Path) -> bool {
    path.iter().any(|component| {
        let Some(name) = component.to_str() else {
            return true;
        };
        let lower = name.to_ascii_lowercase();
        let name = lower.trim_end_matches('~');
        if name.starts_with(".env")
            || matches!(
                name,
                ".ssh"
                    | ".aws"
                    | ".azure"
                    | ".gnupg"
                    | ".kube"
                    | ".docker"
                    | ".password-store"
                    | ".npmrc"
                    | ".pnpmrc"
                    | ".yarnrc"
                    | ".yarnrc.yml"
                    | ".netrc"
                    | ".pypirc"
                    | ".git-credentials"
                    | ".gitcredentials"
                    | ".htpasswd"
                    | ".pgpass"
                    | ".vault-token"
                    | "id_rsa"
                    | "id_ed25519"
                    | "id_ecdsa"
                    | "id_dsa"
                    | "id_ed25519_sk"
                    | "id_ecdsa_sk"
                    | "keystore"
                    | "kubeconfig"
                    | "passwords"
                    | "credentials"
                    | "secrets"
                    | "mark.local.toml"
                    | "mark-ade.md"
            )
        {
            return true;
        }
        let mut parts = name.split('.');
        let stem = parts.next().unwrap_or_default();
        let mut data = false;
        for ext in parts {
            if matches!(
                ext,
                "pem"
                    | "key"
                    | "crt"
                    | "cer"
                    | "p12"
                    | "pfx"
                    | "der"
                    | "jks"
                    | "gpg"
                    | "kdbx"
                    | "keystore"
                    | "keychain"
                    | "ppk"
                    | "ovpn"
                    | "tfstate"
                    | "tfvars"
                    | "secret"
                    | "credentials"
                    | "passwords"
            ) {
                return true;
            }
            data |= matches!(
                ext,
                "json"
                    | "jsonc"
                    | "yaml"
                    | "yml"
                    | "toml"
                    | "ini"
                    | "cfg"
                    | "conf"
                    | "config"
                    | "xml"
                    | "env"
                    | "txt"
                    | "csv"
                    | "dat"
                    | "db"
                    | "sqlite"
                    | "sqlite3"
            );
        }
        let stem = if stem.is_empty() {
            name.trim_start_matches('.')
                .split('.')
                .next()
                .unwrap_or_default()
        } else {
            stem
        };
        if matches!(
            stem,
            "credentials" | "secrets" | "secret" | "id_rsa" | "id_ed25519" | "id_dsa" | "id_ecdsa"
        ) {
            return true;
        }
        if !data {
            return false;
        }
        let stem = stem.replace('_', "-");
        matches!(
            stem.as_str(),
            "auth"
                | "oauth"
                | "authorization"
                | "token"
                | "tokens"
                | "password"
                | "passwords"
                | "keyring"
                | "apikey"
                | "api-key"
                | "api-keys"
        ) || [
            "credential",
            "client-secret",
            "clientsecret",
            "secret",
            "service-account",
            "serviceaccount",
            "access-token",
            "refresh-token",
            "private-key",
            "application-default-credentials",
        ]
        .iter()
        .any(|part| stem.contains(part))
    })
}

#[cfg(test)]
#[test]
fn sensitive_paths_cover_compound_credentials_without_hiding_source_modules() {
    for name in [
        "tmp/.env.local",
        "src/Auth.JSON",
        "config/auth.prod.json",
        "service_account.json",
        "keys/production-service-account-dev.yaml",
        "workspace/.aws/config",
        "project/credentials.backup",
        "app/client_secret_10.json",
        "cert.pem.bak",
        "db/prod.P12",
        "tmp/server.key~",
        "config/.netrc",
        "id_ed25519",
        "dev/tokens.json",
        "foo/.docker/config.json",
        "secrets/a.txt",
        "user/.credentials",
    ] {
        assert!(sensitive(Path::new(name)), "{name}")
    }
    for name in [
        "src/auth.rs",
        "src/api-keys.tsx",
        "src/project/sensitive.rs",
        "config/schema.json",
        "tokens.css",
    ] {
        assert!(!sensitive(Path::new(name)), "{name}")
    }
}
