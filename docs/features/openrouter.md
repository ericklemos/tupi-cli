# Provedor `openrouter`

Provedor `openrouter` em `crates/tupi-providers/src/openrouter.rs`: fala Chat
Completions compatível com OpenAI em `https://openrouter.ai/api/v1`, mas
autentica por chave de API guardada no redb, não por OAuth. Entra no catálogo
do `/models`, no turno principal e no executor do SDD como qualquer outro;
`TUPI_PROVIDER=openrouter` escolhe o destino sem exigir `DEEPSEEK_API_KEY`.

## Conexão e credencial

`/connect openrouter <api-key>` valida a chave em `GET /key` — `/models` é
público e não prova credencial — e só grava depois do 200. A chave vira
`OpenRouterCredentials { api_key }` em JSON, em
`provider_credentials("openrouter")` do redb
(`crates/tupi-app/src/app.rs`, `load_openrouter_credentials` /
`save_openrouter_credentials`). O provedor é registrado na hora e de novo no
boot por `sync_connected_providers`; a seleção salva é resolvida depois do
registry, então reiniciar não exige repetir `TUPI_PROVIDER` nem a chave.
A conexão não seleciona um modelo automaticamente.

O `/connect` é single-flight: uma segunda chamada enquanto a primeira valida
recebe “conexão já em andamento”. Chave recusada não grava nada. O texto
digitado depois de `/connect openrouter ` é mascarado com `•` na linha de
input; a chave nunca entra em telemetria, log, aviso ou sessão.

## Modelos e busca

Ao habilitar o OpenRouter, o Tupi inicializa `providers.openrouter.allowed_models`
no `ai.project.json` com `[]` se o campo ainda não existir. Com a lista vazia
ou ausente, nenhum modelo do OpenRouter pode ser listado, selecionado ou usado,
e o Tupi não consulta seu catálogo. Para liberar modelos, coloque os IDs exatos
que a API usa e reinicie:

```json
{
  "providers": {
    "openrouter": {
      "allowed_models": ["anthropic/claude-3.5-sonnet"]
    }
  }
}
```

O `/models` filtra tanto o catálogo da API quanto o cache pela lista do
projeto. Os outros provedores mantêm o comportamento padrão quando não têm
`allowed_models`. Todo item exibido no `/models` é qualificado com o provedor
(`openrouter/anthropic/claude-3.5-sonnet`, `openrouter/openrouter/auto`), o que
preserva ids que já contêm `/` na hora do `SetModel`.

O modal de modelos tem busca por substring case-insensitive sobre o texto
exibido: digitar filtra, `Backspace` apaga, `↑↓` navegam só o visível, `Enter`
aplica e `Esc` fecha. A linha de dicas mostra `visíveis/total` quando o filtro
reduz a lista.

## Corpo e stream

O corpo manda `model`, `messages`, `stream`, `stream_options.include_usage`,
`tools`, `max_tokens` e, quando o esforço é explícito:

```json
"reasoning": { "effort": "none|low|medium|high|xhigh" }
```

`auto` omite o objeto; `off` vira `none`; os demais degraus mantêm o nome. O
reasoning do assistente volta como `reasoning` somente quando não está vazio,
inclusive em turnos com tools.

O SSE reusa `SseParser` e lê texto, `delta.reasoning`, tool calls fragmentadas,
usage e `prompt_tokens_details.cached_tokens`. Erro no meio do stream chega com
HTTP 200 no topo do chunk: numérico vira o status, `402`/`429` viram
`QuotaExhausted`/`RateLimited`, e código textual/ausente vira `Http 502`
preservando código e mensagem no corpo.

## Limitações

- Não lê `OPENROUTER_API_KEY`; a credencial entra só por `/connect`.
- Não preserva `reasoning_details` completo (blocos cifrados/resumidos); só o
  texto de `delta.reasoning` volta ao provedor. Modelos que exigem os blocos
  completos podem perder continuidade entre tool calls.
- Não importa `context_length` de `/models`: a janela por modelo continua em
  `ai.project.json`.
- Sem roteamento por provedor (`provider.order`), sem contabilidade de
  `usage.cost` e sem modalidades diferentes de texto.

## Verificação

Sem rede: `crates/tupi-providers/tests/openrouter_api.rs` cobre corpo,
credenciais e parsing; `tests/openrouter_stream.rs` cobre `/models`, `/key` e
stream com `TcpListener` local. `crates/tupi-app/tests/openrouter_credentials.rs`
cobre redb e sync; a busca do modal fica nos testes de
`crates/tupi-tui/src/state.rs` e `run.rs`. Comandos:
`cargo test -p tupi-providers`, `-p tupi-app` e `-p tupi-tui`.
