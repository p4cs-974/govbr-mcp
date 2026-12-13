<img src="assets/icon.svg" width="64" height="64" alt="">

# govbr-mcp

Servidor MCP local e não oficial para encontrar serviços do gov.br. O catálogo inclui CPF, certidão de regularidade fiscal, CNIS, Carteira de Trabalho Digital e Meu Imposto de Renda.

## Executar

Use Rust estável com Cargo. O arquivo `.tool-versions` seleciona o Rust estável para quem usa mise.

```sh
cargo build --locked
./target/debug/govbr-mcp
```

O processo aguarda mensagens MCP por stdio. No cliente MCP, substitua o caminho pelo caminho absoluto do binário.

```json
{
  "mcpServers": {
    "govbr": {
      "command": "/caminho/govbr-mcp/target/debug/govbr-mcp",
      "args": []
    }
  }
}
```

Para abrir fichas públicas, instale e conecte o [Browse da Anomaly](https://github.com/anomalyco/browse). Deixe `browse` no PATH do cliente e troque `args` por `["--browse"]`. Essa opção permite abrir abas sem nova confirmação do servidor.

## Encontrar um serviço

1. Peça ao agente "Quero meu extrato de contribuição do INSS". A ferramenta `search_services` recebe `{"query":"Quero meu extrato de contribuição do INSS"}` e busca títulos e expressões cadastradas, ignorando acentos e caixa.
2. Se houver vários resultados, escolha o serviço antes de abrir. `open_service` aceita um identificador do catálogo, como `{"id":"cnis"}`. Os demais são `cpf`, `fiscal`, `ctps` e `ir`.
3. Siga as instruções na ficha oficial. Digite seus dados e faça login somente no site oficial. Não envie credenciais ao agente.

Por padrão, o servidor devolve o link e as instruções. Com `--browse`, chama apenas `tabs` para abrir a ficha numa nova aba. A aba fica aberta. O servidor não lê o conteúdo da página. Se o Browse falhar ou exceder 20 segundos, use o link. O campo `opened` indica se o Browse confirmou a abertura, sem atestar a conclusão do serviço.

## Baixar o extrato CNIS com o guia

A ferramenta `guide_cnis` devolve uma etapa por vez de uma receita fixa. Ela não abre nem lê páginas. Comece com `{"step":"login"}`.

1. `login`: abra https://meu.inss.gov.br/#/login você mesmo, numa aba sua que o agente não controla. Nunca envie senha, código ou CPF ao agente.
2. `search`: abra **Extrato de Contribuições (CNIS)** ou busque CNIS em **Do que você precisa?**. Clique em **Baixar Documento**.
3. `select`: escolha **Vínculos e contribuições**, **Vínculos, contribuições e remunerações** ou **Contribuições por Ano Civil (a partir de 11/2019)**. A escolha inicia o download.
4. `download`: confira nos downloads do navegador se o PDF foi salvo.
5. `done`: conclusão manual. O guia não verifica nem lê o arquivo.

Cada resposta traz `instruction`, os rótulos esperados em `expected_controls`, a pergunta `confirm`, o `next_step` e `recovery` com `missing` e `ambiguous`. O agente deve aguardar sua confirmação antes de avançar. A ferramenta não guarda estado, então qualquer etapa pode ser repetida.

## Resumo local do PDF

Para um resumo, o operador inicia o servidor com `--cnis-pdf CAMINHO`, por exemplo `"args": ["--cnis-pdf", "/home/voce/cnis.pdf"]`. O servidor lê o arquivo uma vez, antes de atender, com o `pdftotext` instalado (pacote poppler-utils). Aceita só arquivo regular de até 20 MiB e espera no máximo 20 segundos. O caminho nunca passa pelo MCP.

Com a opção, aparece a ferramenta `cnis_summary`, que recebe `{}` e devolve um destes formatos:

- `{"status":"recognized","pages":N,"distinct_month_tokens":M}` quando o texto tem "CNIS" e também "Extrato Previdenciário" ou "Cadastro Nacional de Informações Sociais". `M` conta os tokens MM/AAAA distintos e isolados. Não é a quantidade de contribuições.
- `{"status":"unrecognized"}` para outros PDFs, sem mais nada.
- `{"status":"tool_missing"}` quando falta o `pdftotext`.
- `{"status":"failed"}` para arquivo ausente, diretório, arquivo grande demais, PDF inválido ou tempo esgotado.

O resultado não inclui datas, valores, texto ou caminho. O reconhecimento por palavras não comprova autenticidade. PDFs digitalizados sem texto podem não ser reconhecidos.

## Desenvolver com pouco espaço em disco

Use `cargo check --locked` para verificar uma edição sem gerar o executável. Rode `cargo test --locked` e `cargo fmt --check` para validar o projeto. Os testes de PDF chamam `pdftotext`, do pacote poppler-utils (`sudo apt install poppler-utils` no Debian e no Ubuntu). Sem ele, três testes de `tests/stdio.rs` falham em vez de pular; só `reports_missing_pdftotext` verifica o comportamento sem a ferramenta.

O perfil de desenvolvimento mantém compilação incremental e omite informações de depuração. Para investigar com o depurador, use `CARGO_PROFILE_DEV_DEBUG=1 cargo build --locked`. Isso gera artefatos adicionais.

Confira o tamanho com `du -sh target`. Para liberar espaço sem recompilar as dependências, rode `cargo clean -p govbr-mcp` e depois `cargo build --locked`. O primeiro comando também remove o executável local. Reserve `cargo build --release --locked` para distribuição, pois cria outra árvore de compilação.
