use std::path::{Path, PathBuf};

use reqwest::{Certificate, ClientBuilder};

const CERTIFICATE_FILE_VARIABLE: &str = "SSL_CERT_FILE";
const CERTIFICATE_DIRECTORY_VARIABLE: &str = "SSL_CERT_DIR";

pub fn trust_certificate_environment(builder: ClientBuilder) -> ClientBuilder {
    let file = non_empty_variable(CERTIFICATE_FILE_VARIABLE);
    let directories = non_empty_variable(CERTIFICATE_DIRECTORY_VARIABLE);
    if file.is_none() && directories.is_none() {
        return builder;
    }
    let directories = directories
        .map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
        .unwrap_or_default();
    let custom = certificates(file.as_deref().map(Path::new), &directories);
    with_custom_roots(builder, custom)
}

fn non_empty_variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn with_custom_roots(builder: ClientBuilder, custom: Vec<Certificate>) -> ClientBuilder {
    let system = openssl_probe::candidate_cert_dirs()
        .map(Path::to_path_buf)
        .collect::<Vec<_>>();
    let mut roots = certificates(None, &system);
    roots.extend(custom);
    builder.tls_certs_only(roots)
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn with_custom_roots(builder: ClientBuilder, custom: Vec<Certificate>) -> ClientBuilder {
    builder.tls_certs_merge(custom)
}

fn certificates(file: Option<&Path>, directories: &[PathBuf]) -> Vec<Certificate> {
    let mut found = rustls_native_certs::load_certs_from_paths(file, None).certs;
    for directory in directories {
        found.extend(rustls_native_certs::load_certs_from_paths(None, Some(directory)).certs);
    }
    found
        .iter()
        .filter_map(|der| Certificate::from_der(der.as_ref()).ok())
        .collect()
}

#[cfg(test)]
mod http_trust_tests;
