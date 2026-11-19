# Diagnóstico e próximo passo — toda recusa separa quatro causas

Contrato que saiu do plano `reduzir-atrito-tools-workflows`: quando uma tool não
entrega o que foi pedido, a resposta diz **qual das quatro causas** aconteceu e
**qual é o próximo passo que ainda preserva o contrato**. Nenhum diagnóstico
novo executa nada, amplia `shell.allow` ou afrouxa guarda — é texto, e o texto
manda para uma tool já permitida ([ADR 0004](../decisions/0004-controle-por-tool.md)).

## As quatro classes

| classe | como aparece | próximo passo ensinado |
| --- | --- | --- |
| recusa por política | a regra que bloqueia é nomeada (`cargo` fora do shell, tool fora do modo) | a tool equivalente ou a retomada — nunca editar a allowlist |
| entrada malformada | "sintaxe", cabeçalho/contagem do diff, `kind` sem campo | corrigir a entrada, com o campo/marcador apontado |
| indisponibilidade | "NÃO CONFERE", provedor mudo, binário ausente | outra fonte, `fetch` numa URL concreta, equivalente já liberado |
| ausência real de resultado | "0 resultados — o provedor respondeu que não há nada", "Nada indexável aqui" | mudar o eixo da busca, não repetir a mesma chamada |

A regra que vale para todas: **ausência de resultado não é falha de
infraestrutura**, e falha de infraestrutura não é ausência de resultado.

## `lookup`: o schema publica só `ops`

`params::schema` (`crates/tupi-tools/src/tools/lookup/params.rs:411-450`) anuncia
`ops` (`required`, `minItems: 1`), `budget_tokens` e `repeat`; a descrição do topo
diz que o formato canônico é `ops`. O atalho `mode` continua aceito pelo
**parser**, por compatibilidade, mas não é anunciado — anunciado sem os campos,
ele ficava incompleto e convidava a uma chamada que não executava.

Provas: `the_published_schema_requires_ops_per_op_and_announces_no_incomplete_shortcut`
e `one_op_and_many_ops_run_from_the_published_contract`
(`crates/tupi-tools/src/tools/lookup/params.rs`). Contrato da tool em
[`lookup(ops)`](lookup-tool.md).

## `exec` e `test_many`: a falha de teste vem primeiro

`failure_blocks` (`crates/tupi-tools/src/tools/exec/render.rs:34-68`) extrai os
blocos `---- nome stdout ----` do `cargo test` vermelho, com a mensagem do assert
e a localização (`arquivo:linha:coluna`). O `cargo test` imprime os detalhes
**antes** da lista final `failures:`, que carrega só os nomes — cortar a partir
dessa lista devolvia nome sem motivo. Consumidores: `sections_for`
(`crates/tupi-tools/src/tools/exec/diagnostics.rs:65`) e `failure_tail`
(`crates/tupi-tools/src/tools/test_many/mod.rs:112`).

Tetos: `MAX_FAILURE_BLOCKS = 6` blocos por chamada e `MAX_FAILURE_CHARS = 1_200`
por bloco. O truncamento não foi desligado: o que passa dos tetos continua na
seção de saída completa, recuperável por `peek`.

## `patch`: sintaxe inválida ≠ conflito com o disco

`Failure::classify` (`crates/tupi-tools/src/tools/patch/mod.rs:169-177`) separa
duas classes com `MALFORMED_MARKERS` (7 marcadores que o `git apply` só emite
quando o diff em si está quebrado — `corrupt patch`, `patch fragment without
header`, `unrecognized input`, …); o resto é conflito.

`apply_failure` (`:181-203`) usa o mesmo `--check` de antes — nada é escrito — e
muda só o próximo passo ensinado:

- **malformado**: confira os cabeçalhos `diff --git`/`---`/`+++` (cada caminho
  declarado uma vez) e a contagem de cada `@@ -a,b +c,d @@`;
- **conflito**: releia com `read` e edite literalmente com `edit` +
  `expected_hash`, que valida o hash; hunk com pouco contexto falha fácil —
  inclua ~3 linhas de contexto em volta da mudança.

Lote com mais de um arquivo é atômico e a mensagem nomeia o escopo ("lote de N
arquivo(s)"). Rename orienta a validação das referências (importadores).

Provas: `a_blank_context_line_is_applied`, `a_conflict_is_not_reported_as_syntax`,
`a_corrupt_patch_is_reported_as_syntax`,
`a_batch_of_45_changes_is_atomic_and_names_the_failing_file`,
`a_rename_patch_orients_reference_validation` (`crates/tupi-tools/src/tools/patch/mod.rs`).

## `map`: "nada indexável" ≠ diretório vazio

O mapa indexa símbolo de código-fonte. Diretório só com Markdown, jsonl ou config
volta com `0 arquivo(s)` no cabeçalho **e** a explicação honesta:
"Nada indexável aqui: o mapa só enxerga código-fonte com símbolo. Markdown, jsonl
e config (docs/, .agents/) saem com `lookup kind=text`/`kind=lines` ou `read`."
(`MapTool::call`, `crates/tupi-tools/src/tools/map/mod.rs:186-241`). O número
sozinho mentia: parecia diretório vazio.

## Busca web: 0 resultado ≠ provedor mudo ≠ fora do ar

Três desfechos, três textos (`crates/tupi-tools/src/tools/websearch/mod.rs`),
reusados por `research`:

| função | quando | o que diz |
| --- | --- | --- |
| `no_results_note` | resposta bem formada, sem bloco de resultado parseável e sem hit | "0 resultados — o provedor respondeu que não há nada para esta consulta" |
| `unrecognized_note` | resposta com bytes mas nenhum bloco reconhecível (bloqueio/anti-bot, markup novo) | "NÃO CONFERE … Isto não é \"sem resultado\": não conclua que a consulta está vazia" + `fetch` numa URL concreta |
| `unavailable_error` | falha de rede/servidor | erro, não ausência |

Prova: `absence_of_hits_and_unavailability_are_labelled_differently`.

## `shell`: a recusa não convida a editar a allowlist

`ShellTool::refusal` (`crates/tupi-tools/src/tools/shell/mod.rs:449-501`) nomeia
a regra **e** o caminho que não custa poder:

- `cargo` fora `cargo fmt` → a tool `exec` com alvos declarados (`kind
  build|check|test|clippy`, `package`, `target`, `filter`/`exact` só em `test`,
  `task` só em `xtask`); flags do cargo não são aceitas pela tool;
- binário com tool equivalente (`cat`/`grep`/`sed`/`ls`/`curl`/…) **não volta nem
  por `shell.allow`** — o bloqueio é do binário, e `native_hint` aponta a tool;
- runtime externo (`colab`) não roda pelo shell: a recusa entrega verificação
  manual reproduzível (`env` com `kind: vars` para plataforma/variáveis, o aviso
  de runtime desconectado e o passo de reconectar) e registra a sonda nativa como
  decisão pendente ([ADR 0010](../decisions/0010-pendente-sonda-de-runtime-e-modelo.md));
- toda recusa convida a registrar o atrito com `feedback` (`action: "record"`,
  `kind: "refusal"`) em vez de ampliar a allowlist.

Detalhe do binário ausente e da allowlist: [Tool `shell`](shell-tool.md).

## Bloqueio por modo: nomear o modo e a retomada

`mode_block_message` (`crates/tupi-app/src/sdd.rs:253-271`) diz "NÃO — tool `{tool}`
bloqueada no modo SDD (somente leitura …) Nada foi alterado" e ensina o caminho:
registrar o que falta via `sdd` (`upsert_spec`/`set_tasks`), seguir com o mesmo
slug e retomar com `/sdd <slug>` pedindo (por exemplo, "continue"). Fora do SDD a
recusa nomeia o modo corrente e manda usar as tools daquele modo. Retomar não
dispara edição.

Provas: `a_blocked_tool_in_sdd_names_the_mode_and_the_way_to_resume`,
`a_blocked_tool_outside_sdd_names_the_current_mode`.

## Docs: consulta e reindexação são passos diferentes

O aviso de destino do `workflow` (`crates/tupi-tools/src/tools/workflow/mod.rs:245-256`)
separa os dois: `write`/`write_many` com `expected_hash` gravam o artefato;
`docs(action="write")` só aparece quando o modo permite escrita e não substitui a
gravação; `docs(action="map"|"query"|"read")` é leitura pura e **não reindexa**;
`docs(action="refresh")` é passo separado, depois de gravar, nos dois modos — ele
só reconstrói o índice, não escreve nem muda o destino do artefato. O destino
(`docs_folders`, a primeira pasta quando há várias) é declarado antes, não
trocado em silêncio ([ADR 0001](../decisions/0001-cache-do-exec.md)).

## Medição: linha de base de retrabalho

`crates/tupi-app/tests/rework_baseline.rs` é a sonda sobre o `feedback.jsonl`
(`TUPI_FEEDBACK_PATH`, padrão `.agents/tupi/debug/feedback.jsonl`); sem arquivo ela
se declara ignorada. Ela normaliza instantes de 10 e 13 dígitos para o mesmo
instante (ms e s), **conta** os desvios em vez de descartá-los (`ausente`,
`inválida`), agrupa por causa × modo × operação e grava
`target/rework-baseline.txt`.

O relatório declara o que não mede: `retries` (o arquivo tem uma linha por relato,
sem par de chamada), `recusas tardias` (recusa depois do trabalho feito),
`retomadas` (sessão nova, mesma sessão e `/sdd` aparecem iguais) e `cobertura`
(relato é opcional, então o número é piso). Provas:
`ten_and_thirteen_digit_stamps_land_on_the_same_instant`,
`an_unusable_stamp_is_flagged_instead_of_dropped`,
`the_report_separates_cause_mode_and_operation`,
`the_baseline_declares_what_it_cannot_measure`.

## Invariantes

- Nenhum diagnóstico novo executa, escreve ou amplia poder: hint é texto.
- `shell.allow` não cresce nesta iniciativa; validação que aumente poder de
  execução fica fora até decisão arquitetural explícita (ADR 0010 é o registro).
- Truncamento continua declarado e o excedente continua recuperável por `peek`.
- Mudança de sintaxe na entrada pede correção do diff; mudança de estado no disco
  pede releitura + `edit` com hash. As duas nunca aparecem com o mesmo rótulo.

## Limitações conhecidas

- A recusa de composição do `shell` ainda cita a tool `search` para "vários
  padrões no mesmo passo"; a tool que faz isso hoje é `lookup` (`kind: text` com
  `alternatives`/`alternatives`, `kind: semantic` com `keywords`). Texto de aviso,
  não de contrato.
- O bloqueio por modo só é emitido no caminho do turno (`App::send_message`); um
  caminho que monte tools sem passar por ali não ganha a mensagem.
- A linha de base é piso de atrito e não distingue primeira tentativa de retry.
