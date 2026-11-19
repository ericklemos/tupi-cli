<!-- Gerado automaticamente pelo tupi (somente leitura; fonte de verdade no banco local). -->

# Spark: Tupi Acervo Offline com Liquid AI (`spark-liquid-ai-acervo-offline`)

**Status:** draft

## Objetivo

Mapear os pontos de aplicação dos modelos Liquid AI no Tupi e testar a tese de um produto offline de consulta a acervos com evidência verificável. Validar separadamente a recuperação semântica em `archive` e a triagem local com `d1-2B`, antes de mudar qualquer fluxo. Bases: crates/tupi-infer/src/lib.rs:23-32,50-56; crates/tupi-tools/src/archive/scan.rs:37-90; crates/tupi-tools/src/archive/judge.rs:64-137; crates/tupi-tools/src/archive/report.rs:22-46.

## Restrições

- Planejar, não implementar ou baixar modelos nesta sessão. Liquid para tarefas locais explícitas com fallback local; não presumir um roteador local↔API ou trocar o provider principal: docs/rules/local-first.md:19-40.
- `d1-2B` é um decisor, não um gerador; a integração não existe hoje, logo a bancada precisa validar inferência antes de propor adoção: docs/features/d1-decider.md:1-8,42-57; crates/tupi-infer/src/download.rs:65-70.
- Manter OCR/transcrição e busca por termos como referência; não tratar similaridade nem pontuação do modelo como prova: crates/tupi-tools/src/archive/derive.rs:10-26,68-111; crates/tupi-tools/src/archive/scan.rs:37-90; crates/tupi-tools/src/archive/report.rs:22-46.

## Nuances

- Não reapresentar embedding de código como novidade: busca densa tem implementação em crates/tupi-tools/src/tools/search/dense.rs:14-51 e o índice incremental está em crates/tupi-tools/src/space/build.rs:36-65. O uso adjacente é recuperar segmentos de acervo que a busca lexical/fonética não acha (crates/tupi-tools/src/archive/scan.rs:37-90).
- `LFM3-1.7B` para síntese citável e, separadamente, compactação opcional; manter a síntese determinística como referência e não perder locators/hashes/handles. Fontes: docs/decisions/0003-local-first.md:14-33; crates/tupi-domain/src/context.rs:285-339,342-399.
- O salto de produto está em vender revisão local de acervos com cobertura, fontes e lacunas, não o classificador isolado. O journal já explora o decisor em archive/judge: .agents/journals/spark.md:167-198; o dossiê já contém referências e lacunas: crates/tupi-tools/src/archive/report.rs:22-46,68-93. `d1` deve poder se abster, e o veredito do gerador atual não é gabarito: crates/tupi-tools/src/archive/judge.rs:95-137.

## Tasks

- [ ] **T1** Preparar a bancada de acervo
  - Medir o ponto de partida do acervo com perguntas reais anonimizadas ou sintéticas em PT-BR, usando term/prefixo/trigrama/fonética e o gerador já usado para julgamento. Fontes: crates/tupi-tools/src/archive/scan.rs:37-90; crates/tupi-tools/src/archive/judge.rs:64-137; crates/tupi-tools/src/archive/report.rs:22-46.
  - Nuance: Separar gabarito humano, resultados do sistema e tempo de revisão.
  - [ ] **T1.1** Montar gabarito cego em PT-BR — Conjunto de 12 perguntas com segmentos relevantes rotulados, incluindo paráfrases, homônimos e pelo menos uma lacuna de cobertura.
  - [ ] **T1.2** Registrar a linha de base atual — Registrar recall@10, falsos positivos e tempo de revisão do fluxo atual; cada resultado aponta para sua fonte ou é marcado como lacuna.
- [ ] **T2** Testar ganho técnico e valor de produto
  - Rodar as variantes às cegas, sem substituir o fluxo padrão: reaproveitar o padrão de indexação local de crates/tupi-tools/src/space/build.rs:36-65; testar shortlist com d1 de acordo com docs/features/d1-decider.md:1-8,42-57 e o contrato de crates/tupi-tools/src/archive/judge.rs:64-137; validar os localizadores segundo crates/tupi-tools/src/archive/report.rs:22-46,68-93.
  - Nuance: O decisor não deve remover candidatos no primeiro teste. Score não é probabilidade nem prova. A síntese não é requisito para medir o ganho de recuperar/rankear.
  - [ ] **T2.1** Isolar o ganho do LFM2.5 Embedding — Comparar busca atual com união atual+densa em Recall@10 e revisão; relatar onde embeddings recuperam evidências sem termo em comum.
  - [ ] **T2.2** Isolar o ganho do d1 frente ao juiz atual — Confirmar inferência local do d1 antes do A/B; se indisponível, registrar bloqueio. Com runtime, usar os mesmos candidatos e avaliar precisão, recall, abstenções e latência com gabarito humano.
  - [ ] **T2.3** Decidir se vale pilotar com usuário — Mostrar um dossiê curto com fontes e lacunas a um operador. Considerar sinal se a revisão ficar pelo menos 30% mais rápida sem perder evidência do baseline nem introduzir citações inválidas, e anotar se o operador pedir outro acervo.
