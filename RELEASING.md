# Publicar uma release (mantenedor)

> **Planejado, não executado.** Este roteiro é manual. Nada aqui foi feito: não há tag, release nem pacote público de `1.0.0-rc.5`. O CI não publica nada: não tem job de release e não cria tag nem upload para o GitHub.

## Pré-condições

Antes de executar os passos manuais abaixo, todas estas condições precisam estar cumpridas:

- Aceite automatizado de onboarding em Linux (`./tests/acceptance/run.sh` com `.tar.gz` e `.sha256` verificados e `--previous` para rollback real) aprovado com código de saída `0` sem alterar configurações reais do usuário, substituindo a validação manual de onboarding por outra pessoa.
- Aceite conversacional cego em PT-BR com **Claude Agent Sonnet 5.5 High** no binário empacotado via stdio concluído e revisado no candidato a ser publicado, substituindo a antiga revisão conversacional obrigatória no OpenCode (o OpenCode permanece apenas como compatibilidade opcional de cliente stdio).
- Verificação ao vivo supervisionada por um titular no Meu INSS real (`meu.inss.gov.br` / `sso.acesso.gov.br`, incluindo `--automate-cnis` / `cnis_automation`, com login, 2FA, captcha/hCaptcha e consentimento exclusivamente humanos em navegador visível) concluída.
- CI verde no GitHub (`.github/workflows/ci.yml`) no commit candidato atual.
- Limites de escopo e termos de uso da revisão V1-09 respeitados e documentados (`docs/automation.md`): operação somente em navegador visível com login humano, nenhuma alegação de autorização expressa de órgãos públicos e nenhuma automação de serviços da Receita Federal (`cpf`, `fiscal`, `ir`).
- Situação do relato privado de vulnerabilidades conferida (passo 6) e aprovação explícita de Pedro para o candidato e o commit que serão publicados.

## 1. Conferir o commit aprovado

Em um clone limpo, no commit aprovado:

```sh
git clone https://github.com/p4cs-974/govbr-mcp.git govbr-release
cd govbr-release
git checkout <commit-aprovado>
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
test "$(du -m target/release/govbr-mcp | cut -f1)" -le 25
.github/release/package_test.sh
```

## 2. Gerar e conferir o pacote

Publique o pacote que passou pelos aceites. O build não é reproduzível byte a byte: na 1.0.0-rc.5, o binário do artefato `govbr-mcp-x86_64-unknown-linux-gnu` do CI (ubuntu-24.04) era diferente do binário gerado localmente no mesmo commit. Para publicar o pacote do CI, rode os aceites sobre ele antes.

Se gerar o pacote à mão, rode `.github/release/package.sh target/release/govbr-mcp dist` num commit sem mudanças pendentes. Antes de enviar o binário, confira o piso de glibc:

```sh
objdump -T target/release/govbr-mcp | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1
```

O resultado não pode ser maior que `GLIBC_2.39`. Depois confira o arquivo:

```sh
cd dist
sha256sum -c govbr-mcp-1.0.0-rc.5-x86_64-unknown-linux-gnu.tar.gz.sha256
```

A saída deve terminar com `OK`.

## 3. Criar a tag

```sh
git tag -a v1.0.0-rc.5 -m "govbr-mcp 1.0.0-rc.5" <commit-aprovado>
git push origin v1.0.0-rc.5
```

## 4. Criar a release como pré-lançamento

Copie a seção da versão do CHANGELOG para um arquivo de notas:

```sh
awk '/^## \[1\.0\.0-rc\.5\]/ { p = 1; next } /^## / { p = 0 } p' CHANGELOG.md > notas-rc5.md
```

Depois crie a release com os dois arquivos do pacote:

```sh
gh release create v1.0.0-rc.5 --repo p4cs-974/govbr-mcp --verify-tag --prerelease \
  --title "govbr-mcp 1.0.0-rc.5" --notes-file notas-rc5.md \
  govbr-mcp-1.0.0-rc.5-x86_64-unknown-linux-gnu.tar.gz \
  govbr-mcp-1.0.0-rc.5-x86_64-unknown-linux-gnu.tar.gz.sha256
```

## 5. Conferir a release como um usuário

Em uma pasta vazia, baixe os dois arquivos pelos links do README:

```sh
curl -fLO https://github.com/p4cs-974/govbr-mcp/releases/download/v1.0.0-rc.5/govbr-mcp-1.0.0-rc.5-x86_64-unknown-linux-gnu.tar.gz
curl -fLO https://github.com/p4cs-974/govbr-mcp/releases/download/v1.0.0-rc.5/govbr-mcp-1.0.0-rc.5-x86_64-unknown-linux-gnu.tar.gz.sha256
sha256sum -c govbr-mcp-1.0.0-rc.5-x86_64-unknown-linux-gnu.tar.gz.sha256
```

A saída deve terminar com `OK`, e o hash deve ser o mesmo do pacote gerado no passo 2. Se os links derem 404, a release não foi publicada como esperado: pare e corrija antes de avisar alguém.

## 6. Relato privado de vulnerabilidades (passo do mantenedor)

No GitHub, abra **Settings → Code security** do repositório e confira **Private vulnerability reporting**. Se estiver desligado, ative-o. Depois confira se a aba **Security** mostra **Report a vulnerability**. O GitHub só oferece o relato privado em repositório público. Ele foi ativado em 14/12/2026, quando o repositório ficou público. O `SECURITY.md` mantém o caminho de fallback para quem não vir a opção.

## Se algo der errado antes de divulgar

Pare e avise Pedro. A release e a tag só são apagadas com a aprovação dele, com `gh release delete v1.0.0-rc.5 --repo p4cs-974/govbr-mcp --cleanup-tag`. Depois de corrigir o problema, a release é criada de novo a partir do passo 1.
