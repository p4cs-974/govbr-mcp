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
    #[serde(skip)]
    pub generic: &'static [&'static str],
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
            "situação cadastral",
            "situação cadastral do cpf",
            "comprovante de inscrição no cpf",
        ],
        generic: &["receita", "comprovante", "pendência", "situação"],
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
            "positiva com efeitos de negativa",
            "débitos federais",
            "situação fiscal",
            "nada consta",
            "pgfn",
        ],
        generic: &[
            "receita",
            "comprovante",
            "pendência",
            "situação",
            "licitação",
            "união",
            "imóvel rural",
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
        generic: &[
            "extrato",
            "inss",
            "vínculo",
            "contribuição",
            "emprego",
            "registrado",
            "remuneração",
            "salário",
            "histórico",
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
            "carteira digital",
            "ctps",
            "ctps digital",
        ],
        generic: &["carteira", "contrato", "emprego", "registrado"],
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
            "declaração de ajuste anual",
            "declaração retificadora",
            "retificar declaração",
            "restituição",
            "restituição do imposto de renda",
            "dinheiro de volta",
            "malha fina",
        ],
        generic: &[
            "receita",
            "comprovante",
            "pendência",
            "declaração",
            "imposto",
            "extrato",
        ],
        url: "https://www.gov.br/pt-br/servicos/consultar-meu-imposto-de-renda",
        instructions: "Abra o link e entre com uma conta gov.br Prata ou Ouro para consultar declarações, restituição e pendências na malha fina.",
    },
];

const STOPWORDS: [&str; 29] = [
    "a", "o", "e", "de", "da", "do", "das", "dos", "em", "na", "no", "nas", "nos", "um", "uma",
    "com", "que", "pra", "pro", "para", "por", "ao", "aos", "se", "meu", "minha", "meus", "minhas",
    "perante",
];

/// Known services outside the catalog, and taxes or jurisdictions it does not cover. ITR is not
/// vetoed because the federal certificate also serves rural property. A query that names one of
/// them matches nothing.
const OUT_OF_CATALOG: &[&str] = &[
    "passaporte",
    "FGTS",
    "seguro-desemprego",
    "CNH",
    "carteira de motorista",
    "carteira de identidade",
    "carteira de habilitação",
    "RG",
    "título de eleitor",
    "bolsa família",
    "auxílio",
    "benefício",
    "maternidade",
    "pedir aposentadoria",
    "solicitar aposentadoria",
    "municipal",
    "estadual",
    "estado",
    "prefeitura",
    "trabalhistas",
    "IPTU",
    "IPVA",
    "ICMS",
    "IRPJ",
    "imposto de renda pessoa jurídica",
    "imposto de renda da empresa",
];

/// Phrases whose words are not evidence for generic terms: "salário" here is not a salary statement.
const NOT_GENERIC: &[&str] = &["salário mínimo"];

pub fn get(id: ServiceId) -> &'static Service {
    CATALOG
        .iter()
        .find(|s| s.id == id)
        .expect("every id is in the catalog")
}

/// Returns the services that best match `query`.
///
/// A query containing an `OUT_OF_CATALOG` phrase returns nothing. Strong evidence (a title or alias
/// inside the query, or a query of two or more words inside one) returns every such service, ordered
/// by phrase strength, then catalog order. Without it, the services tied on the best generic score
/// are returned, except a single generic hit, which is returned only as a tie of exactly two services.
pub fn search(query: &str) -> Vec<&'static Service> {
    let query = key(query);
    if query.is_empty()
        || OUT_OF_CATALOG
            .iter()
            .any(|term| contains_phrase(&query, &key(term)))
    {
        return Vec::new();
    }
    let words = word_count(&query);
    let generic_query = without_phrases(&query, NOT_GENERIC);
    let mut strong: Vec<(usize, &'static Service)> = Vec::new();
    let mut weak: Vec<&'static Service> = Vec::new();
    let mut weak_best = 0;
    for service in CATALOG.iter() {
        let (strong_score, generic) = score(service, &query, &generic_query, words);
        if strong_score > 0 {
            strong.push((strong_score, service));
        }
        if generic > weak_best {
            weak_best = generic;
            weak.clear();
        }
        if generic == weak_best && generic > 0 {
            weak.push(service);
        }
    }
    if !strong.is_empty() {
        strong.sort_by_key(|(strong_score, _)| std::cmp::Reverse(*strong_score));
        return strong.into_iter().map(|(_, service)| service).collect();
    }
    if weak_best == 1 && weak.len() != 2 {
        return Vec::new();
    }
    weak
}

fn score(service: &Service, query: &str, generic_query: &str, words: usize) -> (usize, usize) {
    let strong = std::iter::once(service.title)
        .chain(service.aliases.iter().copied())
        .filter_map(|phrase| {
            let phrase = key(phrase);
            if contains_phrase(query, &phrase) {
                Some(word_count(&phrase))
            } else if words >= 2 && contains_phrase(&phrase, query) {
                Some(words)
            } else {
                None
            }
        })
        .max()
        .unwrap_or(0);
    let generic = service
        .generic
        .iter()
        .filter(|term| contains_phrase(generic_query, &key(term)))
        .count();
    (strong, generic)
}

/// The key of `query` with every occurrence of each phrase removed, for counting generic hits only.
fn without_phrases(query: &str, phrases: &[&str]) -> String {
    let mut text = format!(" {query} ");
    for phrase in phrases {
        let pattern = format!(" {} ", key(phrase));
        while text.contains(&pattern) {
            text = text.replacen(&pattern, " ", 1);
        }
    }
    text
}

/// Lowercase, accent-free words without stopwords, with plurals folded to singular.
/// Words of five or more letters ending in "oes" or "aes" become "ao" (remunerações,
/// contribuições, declarações) and in "ais" become "al" (municipais, estaduais); other words
/// lose a final "s". Applied to queries and to phrases alike.
fn key(text: &str) -> String {
    normalize(text)
        .split(' ')
        .filter(|w| !w.is_empty() && !STOPWORDS.contains(w))
        .map(singular)
        .collect::<Vec<_>>()
        .join(" ")
}

fn singular(word: &str) -> String {
    if word.len() >= 5 && (word.ends_with("oes") || word.ends_with("aes")) {
        return format!("{}ao", &word[..word.len() - 3]);
    }
    if word.len() >= 5 && word.ends_with("ais") {
        return format!("{}al", &word[..word.len() - 3]);
    }
    word.strip_suffix('s')
        .filter(|stem| stem.len() >= 3)
        .unwrap_or(word)
        .to_string()
}

fn contains_phrase(text: &str, phrase: &str) -> bool {
    format!(" {text} ").contains(&format!(" {phrase} "))
}

fn word_count(key: &str) -> usize {
    key.split(' ').count()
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
    fn generic_terms_tie_until_a_strong_phrase_appears() {
        assert_eq!(ids("meu extrato"), [ServiceId::Cnis, ServiceId::Ir]);
        assert_eq!(ids("minha situação"), [ServiceId::Cpf, ServiceId::Fiscal]);
        assert_eq!(ids("extrato do INSS"), [ServiceId::Cnis]);
    }

    #[test]
    fn plural_and_accent_forms_fold_to_one_key() {
        assert_eq!(
            ids("remunerações registrados"),
            ids("remuneração registrado")
        );
        assert_eq!(ids("remunerações registrados"), [ServiceId::Cnis]);
        assert_eq!(key("contribuições"), key("contribuição"));
        assert_eq!(key("declarações"), key("declaração"));
    }

    #[test]
    fn inss_benefit_requests_are_out_of_catalog() {
        assert!(ids("auxílio-doença do INSS").is_empty());
        assert!(ids("quero o benefício do INSS").is_empty());
    }

    #[test]
    fn minimum_wage_is_not_a_generic_hit() {
        assert!(ids("INSS salário mínimo").is_empty());
        assert!(ids("valor do salário mínimo INSS").is_empty());
        assert!(ids("pensão por morte salário mínimo INSS").is_empty());
        assert_eq!(ids("meu CNIS mostra salário mínimo"), [ServiceId::Cnis]);
        assert_eq!(ids("salário mínimo INSS extrato"), [ServiceId::Cnis]);
        assert_eq!(
            ids("meus vínculos e salário mínimo no INSS"),
            [ServiceId::Cnis]
        );
        assert_eq!(
            ids("contribuição sobre salário mínimo INSS"),
            [ServiceId::Cnis]
        );
        assert_eq!(ids("Quero meu extrato do INSS"), [ServiceId::Cnis]);
        assert_eq!(ids("meus vínculos sem salários"), [ServiceId::Cnis]);
        assert_eq!(ids("imposto de renda salário mínimo"), [ServiceId::Ir]);
    }

    #[test]
    fn inss_contribution_requests_stay_with_cnis() {
        assert_eq!(ids("contribuições do INSS"), [ServiceId::Cnis]);
        assert_eq!(ids("meu extrato"), [ServiceId::Cnis, ServiceId::Ir]);
    }

    #[test]
    fn returns_empty_for_unrelated_or_stopword_queries() {
        assert!(ids("passaporte").is_empty());
        assert!(ids("carteira de motorista").is_empty());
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

    #[test]
    fn single_generic_hit_is_not_a_confident_answer() {
        assert!(ids("contribuição sindical").is_empty());
        assert!(ids("salário mínimo").is_empty());
        assert!(ids("declaração do ITR").is_empty());
        assert!(ids("carteira nova").is_empty());
        assert!(ids("pensão por morte do INSS").is_empty());
    }

    #[test]
    fn two_generic_hits_from_one_service_still_answer() {
        assert_eq!(ids("contrato na minha carteira"), [ServiceId::Ctps]);
        assert_eq!(ids("vínculo sem remuneração"), [ServiceId::Cnis]);
    }

    #[test]
    fn tied_weak_services_still_clarify() {
        assert_eq!(ids("situação"), [ServiceId::Cpf, ServiceId::Fiscal]);
    }

    #[test]
    fn other_taxes_and_jurisdictions_are_vetoed_but_itr_is_not() {
        assert!(ids("certidão negativa municipal").is_empty());
        assert!(ids("certidão negativa estadual ICMS").is_empty());
        assert!(ids("certidão negativa de débitos trabalhistas").is_empty());
        assert!(ids("pedido de restituição do IPTU").is_empty());
        assert_eq!(ids("ITR certidão negativa"), [ServiceId::Fiscal]);
    }

    #[test]
    fn multi_intent_keeps_every_strong_service_strongest_first() {
        assert_eq!(
            ids("meu CPF e minha carteira de trabalho"),
            [ServiceId::Ctps, ServiceId::Cpf]
        );
        assert_eq!(
            ids("extrato do INSS e CPF"),
            [ServiceId::Cnis, ServiceId::Cpf]
        );
    }

    #[test]
    fn identity_card_vetoes_only_the_phrase_not_rg_or_cpf() {
        assert_eq!(ids("CPF da minha identidade"), [ServiceId::Cpf]);
        assert!(ids("carteira de identidade").is_empty());
        assert!(ids("meu RG e o CPF").is_empty());
    }

    #[test]
    fn municipal_and_state_jurisdictions_are_vetoed_in_plural_and_singular() {
        assert_eq!(key("municipais"), key("municipal"));
        assert_eq!(key("estaduais"), key("estadual"));
        assert_eq!(key("federais"), key("federal"));
        assert_eq!(key("nacionais"), key("nacional"));
        assert!(ids("certidão negativa de tributos municipais").is_empty());
        assert!(ids("certidão negativa da prefeitura").is_empty());
        assert!(ids("certidão negativa do estado de São Paulo").is_empty());
    }

    #[test]
    fn income_tax_for_companies_and_maternity_pay_are_vetoed() {
        assert!(ids("imposto de renda pessoa jurídica").is_empty());
        assert!(ids("imposto de renda da empresa").is_empty());
        assert!(ids("salário-maternidade pelo INSS").is_empty());
        assert!(ids("carteira de habilitação").is_empty());
        assert_eq!(
            ids("certidão negativa para habilitação em licitação"),
            [ServiceId::Fiscal]
        );
    }

    #[test]
    fn weak_tie_clarifies_only_between_exactly_two_services() {
        assert!(ids("comprovante do INSS").is_empty());
        assert_eq!(ids("minha situação"), [ServiceId::Cpf, ServiceId::Fiscal]);
        assert_eq!(ids("meu extrato"), [ServiceId::Cnis, ServiceId::Ir]);
    }
}
