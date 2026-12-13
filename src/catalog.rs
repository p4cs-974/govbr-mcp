use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ServiceId {
    Cpf,
    Fiscal,
    Cnis,
    Ctps,
    Ir,
}

#[derive(Debug, Serialize)]
pub struct Service {
    pub id: ServiceId,
    pub title: &'static str,
    #[serde(skip)]
    pub aliases: &'static [&'static str],
    pub url: &'static str,
    pub instructions: &'static str,
}

pub const CATALOG: [Service; 5] = [
    Service {
        id: ServiceId::Cpf,
        title: "Consultar Cadastro de Pessoas Físicas (CPF)",
        aliases: &[
            "cpf",
            "cadastro de pessoa física",
            "situação cadastral do cpf",
            "comprovante de inscrição no cpf",
        ],
        url: "https://www.gov.br/pt-br/servicos/consultar-cadastro-de-pessoas-fisicas",
        instructions: "Na ficha, escolha Consultar Situação do CPF. Preencha seus dados somente no site da Receita e salve o comprovante.",
    },
    Service {
        id: ServiceId::Fiscal,
        title: "Emitir certidão de regularidade fiscal perante a Fazenda Nacional",
        aliases: &[
            "certidão negativa",
            "certidão negativa de débitos",
            "cnd",
            "certidão de regularidade fiscal",
            "certidão positiva com efeitos de negativa",
        ],
        url: "https://www.gov.br/pt-br/servicos/emitir-certidao-de-regularidade-fiscal-perante-a-fazenda-nacional",
        instructions: "Nas etapas do serviço, escolha a certidão de pessoa física, pessoa jurídica ou imóvel rural. Continue no site oficial.",
    },
    Service {
        id: ServiceId::Cnis,
        title: "Emitir extrato de contribuição (CNIS)",
        aliases: &[
            "cnis",
            "extrato previdenciário",
            "extrato de contribuição",
            "extrato de contribuições",
            "contribuições previdenciárias",
            "extrato do inss",
            "contribuições ao inss",
            "tempo de contribuição",
        ],
        url: "https://www.gov.br/pt-br/servicos/emitir-extrato-de-contribuicao-cnis",
        instructions: "Abra o Meu INSS em uma aba sua, fora do controle do agente. Entre com a conta gov.br, procure por \"Extrato de Contribuições (CNIS)\" e clique em “Baixar Documento”. Escolha o tipo de extrato para iniciar o download.",
    },
    Service {
        id: ServiceId::Ctps,
        title: "Obter a Carteira de Trabalho",
        aliases: &[
            "carteira de trabalho",
            "carteira de trabalho digital",
            "ctps",
            "ctps digital",
        ],
        url: "https://www.gov.br/pt-br/servicos/obter-a-carteira-de-trabalho",
        instructions: "Abra o link ou instale o aplicativo Carteira de Trabalho Digital e entre com a conta gov.br. A carteira é gerada a partir do CPF.",
    },
    Service {
        id: ServiceId::Ir,
        title: "Consultar Meu Imposto de Renda",
        aliases: &[
            "imposto de renda",
            "irpf",
            "declaração de imposto de renda",
            "restituição do imposto de renda",
            "malha fina",
        ],
        url: "https://www.gov.br/pt-br/servicos/consultar-meu-imposto-de-renda",
        instructions: "Abra o link e entre com uma conta gov.br Prata ou Ouro para consultar declarações, restituição e pendências na malha fina.",
    },
];

const STOPWORDS: [&str; 13] = [
    "a", "o", "e", "de", "da", "do", "das", "dos", "em", "meu", "minha", "para", "perante",
];

pub fn get(id: ServiceId) -> &'static Service {
    CATALOG
        .iter()
        .find(|s| s.id == id)
        .expect("every id is in the catalog")
}

/// Matches when the query and a title or alias contain one another as whole-word phrases,
/// ignoring case, accents and punctuation. A query of only stopwords matches nothing.
pub fn search(query: &str) -> Vec<&'static Service> {
    let query = normalize(query);
    if query
        .split(' ')
        .all(|w| w.is_empty() || STOPWORDS.contains(&w))
    {
        return Vec::new();
    }
    let query = format!(" {query} ");
    CATALOG
        .iter()
        .filter(|s| {
            std::iter::once(s.title)
                .chain(s.aliases.iter().copied())
                .any(|phrase| {
                    let phrase = format!(" {} ", normalize(phrase));
                    phrase.contains(&query) || query.contains(&phrase)
                })
        })
        .collect()
}

pub(crate) fn normalize(text: &str) -> String {
    let folded: String = text
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(query: &str) -> Vec<ServiceId> {
        search(query).iter().map(|s| s.id).collect()
    }

    #[test]
    fn ignores_accents_case_and_punctuation() {
        assert_eq!(ids("CERTIDÃO NEGATIVA"), [ServiceId::Fiscal]);
        assert_eq!(ids("certidao negativa"), [ServiceId::Fiscal]);
        assert_eq!(ids("extrato previdenciario!"), [ServiceId::Cnis]);
    }

    #[test]
    fn matches_phrase_inside_a_sentence() {
        assert_eq!(
            ids("Quero meu extrato de contribuição do INSS"),
            [ServiceId::Cnis]
        );
        assert_eq!(ids("quero ver meu imposto de renda"), [ServiceId::Ir]);
        assert_eq!(
            ids("Preciso da carteira de trabalho digital"),
            [ServiceId::Ctps]
        );
    }

    #[test]
    fn matches_partial_phrase_of_a_title() {
        assert_eq!(ids("pessoas físicas"), [ServiceId::Cpf]);
        assert_eq!(ids("fazenda nacional"), [ServiceId::Fiscal]);
    }

    #[test]
    fn returns_empty_for_unrelated_or_stopword_queries() {
        assert!(ids("passaporte").is_empty());
        assert!(ids("de").is_empty());
        assert!(ids("  ").is_empty());
        assert!(ids("cpfx").is_empty());
    }

    #[test]
    fn urls_are_official_gov_br_service_pages() {
        for service in &CATALOG {
            assert!(
                service
                    .url
                    .starts_with("https://www.gov.br/pt-br/servicos/")
            );
            assert_eq!(get(service.id).url, service.url);
        }
    }
}
