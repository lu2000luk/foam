//! Questions to the npm registry, asked directly. Starting `npm` for them takes seconds.
use crate::cmd::upgrade::{fits, version};
use anyhow::{Context, Result};
use serde_json::Value;
use std::time::Duration;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// What the registry has at a path, in the short form without readmes.
fn get(path: &str) -> Result<Value> {
    // Windows and macOS bring their own TLS, with the certificates a company adds. Linux has no single one.
    let tls = if cfg!(target_os = "linux") { TlsConfig::default() } else { TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build() };
    let agent: Agent = Agent::config_builder().tls_config(tls).timeout_global(Some(Duration::from_secs(20))).build().into();
    let answer = agent.get(format!("https://registry.npmjs.org/{path}")).header("Accept", "application/vnd.npm.install-v1+json, application/json").call()?;
    Ok(serde_json::from_reader(answer.into_body().into_reader())?)
}

/// The version behind each tag of a package, like `latest`.
pub fn tags(package: &str) -> Result<Value> {
    get(&format!("-/package/{package}/dist-tags")).with_context(|| format!("could not look up {package} on npm, check your connection"))
}

/// Newest stable version of a package.
pub fn latest(package: &str) -> Result<String> {
    tags(package)?["latest"].as_str().map(String::from).with_context(|| format!("npm returned no newest version for {package}"))
}

/// The package.json of the version that a tag, a version or a range like `^1.2.0` stands for. None when there is none or the range is more complex.
pub fn manifest(package: &str, wanted: &str) -> Result<Option<Value>> {
    Ok(choose(&get(package)?, wanted))
}

fn choose(package: &Value, wanted: &str) -> Option<Value> {
    let versions = package["versions"].as_object()?;
    let name = package["dist-tags"][wanted].as_str().unwrap_or(wanted);
    let range = || {
        let ([_, _, _], stable, _) = version(wanted.strip_prefix(['^', '~'])?)?;
        let usable = versions.keys().filter(|v| fits(v, wanted)).filter_map(|v| Some((version(v)?, v))).filter(|(v, _)| v.1 || !stable);
        versions.get(usable.max()?.1)
    };
    versions.get(name).or_else(range).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chooses_like_npm() {
        let package = json!({ "dist-tags": { "latest": "2.0.0", "next": "3.0.0-rc.1" }, "versions": {
            "1.2.0": "1.2.0", "1.2.9": "1.2.9", "1.10.0": "1.10.0", "1.11.0-rc.1": "1.11.0-rc.1", "2.0.0": "2.0.0", "3.0.0-rc.1": "3.0.0-rc.1" } });
        let pick = |wanted: &str| choose(&package, wanted).map(|v| v.as_str().unwrap().to_string());
        for (wanted, got) in [("latest", "2.0.0"), ("next", "3.0.0-rc.1"), ("1.2.0", "1.2.0"), ("~1.2.0", "1.2.9"), ("^1.2.0", "1.10.0"), ("^3.0.0-rc.0", "3.0.0-rc.1")] {
            assert_eq!(pick(wanted).as_deref(), Some(got), "{wanted}");
        }
        for wanted in ["^4.0.0", "9.9.9", ">=1.0.0 <2", "1.x", ""] {
            assert_eq!(pick(wanted), None, "{wanted}");
        }
    }
}
