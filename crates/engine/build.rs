//! Rebuild the crate when a migration, a translation, a template or a
//! static file changes, because the binary holds them.
//!
//! The provider catalog turns on its optional providers (Slack, WhatsApp)
//! when their files are present, and gives the flags to this script through
//! its `links` metadata. The same `cfg(provider_slack)` and
//! `cfg(provider_whatsapp)` flags here let the tests of these providers
//! compile only when the catalog has them: the public copy has only email
//! and Telegram.

fn main() {
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=locales");
    println!("cargo:rerun-if-changed=templates");
    println!("cargo:rerun-if-changed=static");
    for name in ["slack", "whatsapp"] {
        let variable = format!("DEP_CRONCHK_PROVIDERS_{}", name.to_uppercase());
        println!("cargo::rerun-if-env-changed={variable}");
        println!("cargo::rustc-check-cfg=cfg(provider_{name})");
        if std::env::var_os(&variable).is_some() {
            println!("cargo::rustc-cfg=provider_{name}");
        }
    }
}
