# Modelo por subagente

Em `ai.project.json`, configure `agents.<nome>.model` para escolher o modelo de
`explore` ou `writer` sem mudar o modelo da sessão principal:

```json
{
  "agents": {
    "explore": { "model": "local/lfm3" },
    "writer": { "model": "openai-plan/gpt-6.2-sol" }
  }
}
```

`local/lfm3` usa o gerador compartilhado do provedor local. As outras referências
`provedor/modelo` usam o provedor registrado com as credenciais e, quando
aplicável, a lista `providers.<provedor>.allowed_models` do projeto. IDs de
modelo podem conter barras, como `openrouter/anthropic/<modelo>`.

Escolher um provedor remoto envia a ele o pedido e os trechos de contexto que
o subagente reuniu. O modelo não recebe ferramentas; as permissões do
`explore` e do `writer` não mudam.

Se `model` estiver ausente para um agente, o valor legado `lfm3` em
`configs/subagents/<nome>.ron` seleciona `local/lfm3`. Caminhos `.gguf` não são
mais aceitos nessa configuração. Um valor explícito inválido, um provedor
indisponível ou uma geração incompleta faz a delegação falhar sem tentar
outro modelo. A configuração do outro agente não muda.
