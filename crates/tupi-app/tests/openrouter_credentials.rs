//! Credenciais do `openrouter` no redb: grava, reabre, sincroniza e registra
//! sem rede.

use std::sync::Arc;

use tupi_app::App;
use tupi_kernel::ProviderRegistry;
use tupi_providers::openrouter::{OpenRouterCredentials, PROVIDER_ID};

fn temp_store(tag: &str) -> std::path::PathBuf {
    let path =
        std::env::temp_dir().join(format!("tupi-openrouter-{tag}-{}.redb", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

#[test]
fn openrouter_credentials_survive_store_reopen_and_register() {
    let path = temp_store("reopen");
    let creds = OpenRouterCredentials {
        api_key: "sk-or-abc".into(),
    };

    let store_one = Arc::new(tupi_store::Store::open(&path).unwrap());
    App::save_openrouter_credentials(&store_one, &creds).unwrap();
    assert_eq!(
        store_one.connected_providers().unwrap(),
        vec![PROVIDER_ID.to_string()]
    );
    assert_eq!(
        App::load_openrouter_credentials(&store_one).expect("credencial no redb"),
        creds
    );
    assert_eq!(App::load_selected_model(&store_one), None);

    drop(store_one);

    let reopened = Arc::new(tupi_store::Store::open(&path).unwrap());
    let registry = ProviderRegistry::new();
    App::sync_connected_providers(&registry, Some(&reopened));

    assert_eq!(registry.ids(), vec![PROVIDER_ID.to_string()]);
    assert!(registry.get(PROVIDER_ID).is_some());

    drop(registry);
    drop(reopened);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn corrupt_or_empty_credentials_are_ignored() {
    assert_eq!(OpenRouterCredentials::from_json_str("não é json"), None);
    assert_eq!(
        OpenRouterCredentials::from_json_str(r#"{"api_key":""}"#),
        None
    );
}
