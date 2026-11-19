use tupi_providers::local::{Family, Quant, normalize_with, parse_model};

const GIB: u64 = 1024 * 1024 * 1024;

#[test]
fn gpu_stops_at_q8_even_with_headroom() {
    assert_eq!(Family::Lfm3.choose(Some(8 * GIB), true), Some(Quant::Q8));
    for family in Family::ALL {
        assert_eq!(family.choose(Some(16 * GIB), true), Some(Quant::Q8));
    }
}

#[test]
fn unsupported_model_ids_are_not_normalized_into_valid_choices() {
    for id in ["lfm3-bf16", "lfm2.5-bf16", "lfm2.5-mini-bf16", "unknown"] {
        assert_eq!(parse_model(id), None);
        assert_eq!(normalize_with(id, Some(16 * GIB), true), id);
    }
}

#[test]
fn gpu_falls_back_through_the_quantized_ladder() {
    assert_eq!(Family::Lfm3.choose(Some(5 * GIB), true), Some(Quant::Q8));
    assert_eq!(Family::Lfm3.choose(Some(4 * GIB), true), Some(Quant::Q6));
    assert_eq!(
        Family::Lfm3.choose(Some(7 * GIB / 2), true),
        Some(Quant::Q5)
    );
    assert_eq!(Family::Lfm3.choose(Some(3 * GIB), true), Some(Quant::Q4));
}

#[test]
fn cpu_never_picks_bf16_and_climbs_to_q8_with_room() {
    assert_eq!(Family::Lfm3.choose(Some(16 * GIB), false), Some(Quant::Q8));
    assert_eq!(Family::Lfm3.choose(Some(5 * GIB), false), Some(Quant::Q5));
    assert_eq!(Family::Lfm3.choose(Some(3 * GIB), false), Some(Quant::Q4));
}

#[test]
fn the_small_families_fit_where_lfm3_does_not() {
    assert_eq!(Family::Lfm3.choose(Some(GIB), false), None);
    assert_eq!(Family::Lfm25.choose(Some(GIB), false), Some(Quant::Q4));
    assert_eq!(Family::Mini.choose(Some(GIB), false), Some(Quant::Q8));
    assert_eq!(Family::Mini.choose(Some(GIB / 5), false), None);
}

#[test]
fn artifact_metadata_matches_published_files() {
    let cases = [
        (
            Family::Lfm3,
            Quant::Q8,
            "LFM3-1.7B-Q8_0.gguf",
            1_846_238_496,
        ),
        (
            Family::Lfm3,
            Quant::Q4,
            "LFM3-1.7B-Q4_K_M.gguf",
            1_099_627_808,
        ),
        (
            Family::Lfm25,
            Quant::Q8,
            "LFM2.5-1.2B-Instruct-Q8_0.gguf",
            1_246_253_888,
        ),
        (
            Family::Mini,
            Quant::Q4,
            "LFM2.5-350M-Q4_K_M.gguf",
            229_312_224,
        ),
    ];
    for (family, quant, file, bytes) in cases {
        let artifact = family.artifact(quant).expect("artefato publicado");
        assert_eq!(artifact.file, file);
        assert_eq!(artifact.bytes, bytes);
        assert_eq!(artifact.sha256.len(), 64);
        assert!(artifact.sha256.chars().all(|c| c.is_ascii_hexdigit()));
    }
}

#[test]
fn model_id_carries_the_quant_the_user_will_run() {
    assert_eq!(Family::Lfm3.model_id(Quant::Q8), "lfm3-q8");
    assert_eq!(Family::Mini.model_id(Quant::Q4), "lfm2.5-mini-q4");
    assert_eq!(
        parse_model("lfm2.5-mini-q4"),
        Some((Family::Mini, Some(Quant::Q4)))
    );
}

#[cfg(feature = "local-mistral")]
#[tokio::test]
async fn local_provider_lists_one_canonical_lfm3() {
    use tupi_kernel::Provider;
    let provider = tupi_providers::local::LocalProvider::new();
    assert_eq!(provider.id(), "local");
    let models = provider.list_models().await.unwrap();
    assert!(!models.is_empty(), "sem modelo local listado");
    for model in &models {
        let (family, quant) = parse_model(model).expect("id de família");
        if family == Family::Lfm3 {
            assert_eq!(model, "lfm3");
        } else {
            assert_eq!(family.model_id(quant.expect("quant explícito")), *model);
        }
    }
}
