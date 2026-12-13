# Changelog

## [1.0.0-rc.3] - 2026-12-13

> Candidato local, não publicado. Ainda não há tag, release publicada nem pacote público. Substitui a 1.0.0-rc.2.

### Corrigido

- Depois que o cliente cancela uma chamada de `cnis_summary` com `--pick-cnis` enquanto o PDF está sendo processado, inclusive quando expira o tempo limite do próprio cliente (como o `timeout.execution` do OpenCode), o `pdftotext` fechado não fica mais como processo zumbi com o servidor ocioso. Ele é recolhido em instantes. O limite de 20 s de processamento e os demais limites não mudaram.

### Pendências antes da publicação

- Aprovação do candidato por Pedro.
- Instalação do binário por uma segunda pessoa, sem Rust, com a jornada em português e o cancelamento.
- Conversas em linguagem natural no OpenCode.
- Jornada autenticada de um titular no Meu INSS.
- Primeira execução real do CI no GitHub.
- Confirmação de que o relato privado de vulnerabilidades do GitHub está ativo.
- Criação da tag e da release.

## [1.0.0-rc.2] - 2026-12-13

> Candidato local, não publicado. Ainda não há tag, release publicada nem pacote público. Substitui a 1.0.0-rc.1.

### Corrigido

- Depois que o cliente cancela uma chamada de `cnis_summary` com `--pick-cnis`, inclusive quando expira o tempo limite do próprio cliente (como o `timeout.execution` do OpenCode), o Zenity fechado não fica mais como processo zumbi com o servidor ocioso. Ele é recolhido em instantes. No limite de 120 s do diálogo, o servidor agora espera o Zenity terminar antes de responder.

### Adicionado

- Licença MIT: arquivo `LICENSE` no pacote e `license` no `Cargo.toml`.
- Ícone `assets/icon.svg` no pacote, para o `README.md` mostrar o ícone também dentro do arquivo.
- Autoteste offline do script de empacotamento (`.github/release/package_test.sh`), executado no CI antes do empacotamento.

### Alterado

- Canal planejado: GitHub Releases de `p4cs-974/govbr-mcp`. Nada foi publicado ainda.
- Plataforma confirmada: Linux x86-64, com glibc 2.39 ou mais recente.
- `.github/release/allowlist.txt` é a única lista de arquivos do pacote. O script copia, confere e recusa o que não estiver nela.

### Pendências antes da publicação

- Aprovação do candidato por Pedro.
- Instalação do binário por uma segunda pessoa, sem Rust, com a jornada em português e o cancelamento.
- Conversas em linguagem natural no OpenCode.
- Jornada autenticada de um titular no Meu INSS.
- Primeira execução real do CI no GitHub.
- Confirmação de que o relato privado de vulnerabilidades do GitHub está ativo.
- Criação da tag e da release.

## [1.0.0-rc.1] - 2026-12-13

> Candidato local, não publicado. Ainda não há tag, pacote público nem licença.

### Adicionado

- Catálogo com cinco serviços do gov.br: CPF, certidão de regularidade fiscal federal, CNIS, Carteira de Trabalho Digital e Meu Imposto de Renda.
- `search_services`: busca por frase em português, sem diferenciar acentos nem caixa. Um resultado indica o serviço. Vários resultados pedem esclarecimento. Nenhum resultado informa que o serviço não está coberto.
- `open_service`: devolve o link oficial. Com `--browse`, abre a ficha pública numa nova aba do Browse, somente quando a ferramenta é chamada.
- `guide_cnis`: guia de cinco etapas (`login`, `search`, `select`, `download`, `done`) para baixar o extrato CNIS no Meu INSS. Não guarda estado entre chamadas e não abre nem lê páginas.
- `cnis_summary` em dois modos: `--cnis-pdf CAMINHO`, com o arquivo indicado ao iniciar, e `--pick-cnis`, com um seletor local em cada chamada. Os dois modos são excludentes. Usar os dois juntos encerra com código 2.
- Cancelamento: se o cliente cancelar a chamada, o diálogo do seletor é fechado. Se o cliente se desconectar, o diálogo também fecha em alguns segundos.
- `serverInfo` com `name` igual a `govbr-mcp` e a versão do pacote.

### Segurança e privacidade

- O servidor não pede nem recebe CPF, senha ou código. O guia manda você fazer login numa aba sua, que o agente não controla.
- Nenhuma ferramenta aceita caminho ou URL vindo do agente. O PDF é indicado por você ao iniciar o servidor ou escolhido por você no seletor.
- Do PDF sai só o resumo: estado do reconhecimento, número de páginas e quantidade de referências MM/AAAA distintas. Não saem texto, datas, valores nem caminho.
- O servidor não lê a pasta de Downloads, não guarda resultados entre chamadas do seletor e não cria arquivos próprios.
- Limites: 20 MiB de arquivo, 8 MiB de texto extraído, 20 s para leitura e `pdftotext`, 120 s de diálogo aberto e 20 s para o Browse.
- O próprio servidor não abre conexões de rede. Executa apenas programas locais: `browse`, `zenity` e `pdftotext`.

### Limitações conhecidas

- Somente Linux x86-64.
- A busca usa expressões cadastradas e pode indicar um serviço vizinho. Caso conhecido: a pergunta "quanto vou pagar de imposto de renda se vender meu carro usado?" devolve Meu Imposto de Renda.
- O reconhecimento por palavras não comprova origem, titularidade, autenticidade, tempo de contribuição nem direito a benefício.
- No modo `--pick-cnis`, o cliente precisa de tempo limite de pelo menos 150 s para a chamada. No OpenCode 2.5.1, isso é `timeout.execution` (em milissegundos) em `mcp.servers.<nome>`.
- Em área de trabalho real, o GTK pode registrar o PDF escolhido em `recently-used.xbel`. O servidor não controla esse registro.
- O guia depende dos rótulos atuais do Meu INSS. Se eles mudarem, o guia pede só o texto visível da tela e indica a ficha oficial.
- Os nomes no portal autenticado podem diferir da ficha pública.
- PDFs digitalizados sem texto podem não ser reconhecidos.

### Pendências antes da publicação

- Licença: decisão do mantenedor. Nenhuma licença foi concedida.
- Canal e plataforma de publicação: ainda não definidos.
- Revisão humana das conversas da jornada, pelo mantenedor (Pedro).
- Instalação do binário por uma segunda pessoa, sem Rust.
- Jornada autenticada de um titular no Meu INSS (login, segundo fator, consentimento e escolha do tipo de extrato): ainda não executada.
- Conversas em linguagem natural no OpenCode: ainda não executadas.
