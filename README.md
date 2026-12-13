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

```text
govbr-mcp [--browse] [--cnis-pdf CAMINHO | --pick-cnis]
```

- `--browse`: abre fichas públicas no Browse. Veja abaixo.
- `--cnis-pdf CAMINHO`: confere o PDF do CNIS que você indicou ao iniciar o servidor.
- `--pick-cnis`: abre um seletor de arquivos local quando o agente pede a conferência.

`--cnis-pdf` e `--pick-cnis` não podem ser usados juntos. Repetir uma opção também é erro, e `--pick-cnis` não aceita valor. Um valor de `--cnis-pdf` não pode começar com `--`; para um arquivo com esse nome, use `./` antes dele (por exemplo `./--nome.pdf`). Nesses casos o servidor escreve o uso no stderr, não escreve nada no stdout, não lê arquivo e não abre diálogo. Sai com código 2.

No cliente MCP, use um destes `args`:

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

- Sem conferência de PDF: `"args": []`.
- Com seletor: `"args": ["--pick-cnis"]`.
- Com arquivo fixo: `"args": ["--cnis-pdf", "/home/voce/cnis.pdf"]`.
- Com Browse e seletor: `"args": ["--browse", "--pick-cnis"]`.

Ao receber `initialize`, o servidor responde com `serverInfo.name` igual a `govbr-mcp` e a versão do pacote (hoje `0.1.0`).

Para abrir fichas públicas, instale e conecte o [Browse da Anomaly](https://github.com/anomalyco/browse). Deixe `browse` no PATH do cliente e use `"args": ["--browse"]`. Essa opção permite abrir abas sem nova confirmação do servidor.

## Encontrar um serviço

1. Peça ao agente "Quero meu extrato de contribuição do INSS". A ferramenta `search_services` recebe `{"query":"Quero meu extrato de contribuição do INSS"}` e busca títulos e expressões cadastradas, ignorando acentos e caixa.
2. Veja quantos resultados voltaram:
   - Um resultado: é o serviço indicado. O agente pode abrir a ficha com `open_service`.
   - Vários resultados: o pedido é ambíguo ou tem mais de um serviço. O agente pergunta qual você quer e não escolhe por você.
   - Lista vazia: o serviço está fora do catálogo ou o pedido está vago demais. O agente diz que não está coberto ou pede para reformular.

   `open_service` aceita um identificador do catálogo, como `{"id":"cnis"}`. Os demais são `cpf`, `fiscal`, `ctps` e `ir`.
3. Siga as instruções na ficha oficial. Digite seus dados e faça login somente no site oficial. Não envie credenciais ao agente.

Por padrão, o servidor devolve o link e as instruções. Com `--browse`, chama apenas `tabs` para abrir a ficha numa nova aba. A aba fica aberta. O servidor não lê o conteúdo da página. Se o Browse falhar ou exceder 20 segundos, use o link. O campo `opened` indica se o Browse confirmou a abertura, sem atestar a conclusão do serviço.

## Baixar o extrato CNIS com o guia

A ferramenta `guide_cnis` devolve uma etapa por vez de uma receita fixa. Ela não abre nem lê páginas. Comece com `{"step":"login"}`.

1. `login`: abra https://meu.inss.gov.br/#/login você mesmo, numa aba sua que o agente não controla. Nunca envie senha, código ou CPF ao agente.
2. `search`: abra **Extrato de Contribuições (CNIS)** ou busque CNIS em **Do que você precisa?**. Clique em **Baixar Documento**.
3. `select`: escolha **Vínculos e contribuições**, **Vínculos, contribuições e remunerações** ou **Contribuições por Ano Civil (a partir de 11/2019)**. A escolha inicia o download. O agente não escolhe o tipo de extrato por você. A opção com remunerações inclui valores de salário.
4. `download`: confira nos downloads do navegador se o PDF foi salvo.
5. `done`: conclusão manual. O guia não verifica nem lê o arquivo. Ele só segue adiante depois que você confirma que o PDF foi salvo. Depois, o agente pergunta se você quer a conferência opcional do PDF (veja abaixo).

Cada resposta traz:

- `instruction`: o que fazer nesta etapa.
- `entry_controls`: rótulos em que basta um para começar a etapa.
- `expected_controls`: rótulos que você deve encontrar na tela, em qualquer ordem.
- `interruptions`: telas que podem surgir no meio da etapa. No login, são o segundo fator (verificação em duas etapas), o consentimento para o Meu INSS usar os dados da sua conta e o consentimento recusado. Você decide nessas telas. O agente não digita código nem autoriza nada no seu lugar.
- `confirm` e `next_step`: a pergunta a ser respondida e a etapa seguinte. O agente avança só depois do seu sim.
- `recovery`: o que fazer quando um controle não aparece (`missing`), há opções parecidas (`ambiguous`), a sessão expira ou a tela de login volta (`session_expired`), ou você quer parar (`cancel`).
- `manual_completion`: `true` só em `done`.

O agente não afirma que o download aconteceu sem a sua confirmação. A ferramenta não guarda estado, então qualquer etapa pode ser repetida.

## Conferência local do PDF

A conferência é opcional e só roda quando você pede. Os dois modos expõem `cnis_summary`, que recebe `{}`. Nenhum modo aceita caminho ou URL vindo do agente.

| | `--cnis-pdf CAMINHO` | `--pick-cnis` |
|---|---|---|
| Quem escolhe o arquivo | O operador, ao iniciar o servidor | Você, num diálogo local em cada chamada |
| Quando o arquivo é lido | Uma vez, antes de o servidor atender | Na chamada, depois que você escolhe |
| Chamada repetida | Devolve o mesmo resumo | Abre outro diálogo; nenhum resultado anterior é reaproveitado |

### Modo pré-carregado: `--cnis-pdf CAMINHO`

O servidor lê o arquivo uma vez, antes de atender, com o `pdftotext` instalado (pacote poppler-utils). Guarda só o resumo, nunca o texto.

A ferramenta devolve um destes formatos:

- `{"status":"recognized","pages":N,"distinct_month_tokens":M}` quando o texto tem "CNIS" e também "Extrato Previdenciário" ou "Cadastro Nacional de Informações Sociais". `M` conta os tokens MM/AAAA distintos e isolados. Não é a quantidade de contribuições.
- `{"status":"unrecognized"}` para outros PDFs, sem mais nada.
- `{"status":"tool_missing"}` quando falta o `pdftotext`.
- `{"status":"failed"}` para arquivo ausente, diretório, arquivo grande demais, PDF inválido ou tempo esgotado.

O resultado não inclui datas, valores, texto ou caminho.

### Modo seletor: `--pick-cnis`

Nada é lido ao iniciar o servidor. Cada chamada de `cnis_summary` abre um diálogo de arquivos (Zenity) na área de trabalho do usuário. O título do diálogo é:

> Escolha o PDF do CNIS. O agente recebe só o reconhecimento, as páginas e a quantidade de referências MM/AAAA. Nenhum texto, valor, data ou caminho é compartilhado.

O modo precisa de `zenity`, de `pdftotext` (poppler-utils) e de uma variável `DISPLAY`, `WAYLAND_DISPLAY` ou `BROADWAY_DISPLAY` com valor. Sem isso, o status é `no_desktop` e nenhum diálogo abre.

A resposta tem os mesmos campos do modo pré-carregado, mais `message`, em português. Os status `recognized`, `unrecognized`, `tool_missing` e `failed` têm o mesmo sentido. Estes são extras:

- `cancelled`: você fechou ou cancelou o diálogo. Nada foi lido.
- `busy`: já há um diálogo aberto neste servidor. Só um por vez.
- `no_desktop`: não há ambiente gráfico para abrir o diálogo.
- `picker_missing`: o Zenity não está instalado.
- `picker_timeout`: o diálogo ficou aberto além do limite e foi fechado.
- `picker_failed`: o seletor terminou com erro ou devolveu uma resposta inválida.

Cada chamada é uma nova escolha. O servidor não guarda resultado entre chamadas.

## Como recusar ou cancelar

- Você pode dizer não. Nesse caso o agente não chama `cnis_summary` e encerra sem abrir arquivos.
- Se você fechar ou cancelar o diálogo, o status é `cancelled` e nada é lido.
- O cliente pode cancelar a chamada. Nesse caso o diálogo fecha e o seletor fica livre para a próxima chamada. Se o cliente se desconectar com o diálogo aberto, o servidor fecha o diálogo ao sair, em alguns segundos.

## Tempo, privacidade e limites

- O diálogo fica aberto até 120 s. Depois da escolha, a leitura e o `pdftotext` têm 20 s no total. Configure o tempo limite de ferramentas do cliente para pelo menos 150 s. No OpenCode 2.5.1, esse limite é `timeout.execution` (em milissegundos) na entrada do servidor. Sem ele, chamadas de até 100 s concluíram no teste com diálogo falso. Com `150000`, o limite cobre 120 s + 20 s. Ao expirar, o OpenCode cancela a chamada e o servidor fecha o diálogo:

  ```json
  {
    "$schema": "https://opencode.ai/config.json",
    "mcp": { "servers": { "govbr": {
      "type": "local",
      "command": ["/caminho/govbr-mcp/target/debug/govbr-mcp", "--pick-cnis"],
      "timeout": { "execution": 150000 }
    } } }
  }
  ```
- Em uma área de trabalho real, o GTK pode registrar o arquivo escolhido na lista de arquivos recentes (`recently-used.xbel`). O servidor não controla esse registro.
- Aceita só arquivo regular de até 20 MiB. O texto extraído tem limite de 8 MiB.
- O reconhecimento por palavras não comprova origem, titularidade, autenticidade, tempo de contribuição nem direito a benefício. Uma referência MM/AAAA pode aparecer por vários motivos. PDFs digitalizados sem texto podem não ser reconhecidos.

## Desenvolver com pouco espaço em disco

Use `cargo check --locked` para verificar uma edição sem gerar o executável. Rode `cargo test --locked` e `cargo fmt --check` para validar o projeto. Os testes que geram PDF sintético ou usam o `pdftotext` real precisam dele no PATH (`sudo apt install poppler-utils` no Debian e no Ubuntu). Sem ele, esses testes falham. A ausência da ferramenta é coberta por `reports_missing_pdftotext` em `tests/stdio.rs` e por `missing_pdftotext_is_tool_missing` em `tests/document.rs`. Os testes de seletor usam um Zenity falso. O teste com Zenity real está marcado com `#[ignore]` e exige área de trabalho.

O perfil de desenvolvimento mantém compilação incremental e omite informações de depuração. Para investigar com o depurador, use `CARGO_PROFILE_DEV_DEBUG=1 cargo build --locked`. Isso gera artefatos adicionais.

Confira o tamanho com `du -sh target`. Para liberar espaço sem recompilar as dependências, rode `cargo clean -p govbr-mcp` e depois `cargo build --locked`. O primeiro comando também remove o executável local. Reserve `cargo build --release --locked` para distribuição, pois cria outra árvore de compilação.
