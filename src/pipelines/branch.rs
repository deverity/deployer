//! Branch do pipeline: nome exato, padrao glob ou lista separada por virgula.

use globset::{Glob, GlobBuilder};

const WILDCARDS: [char; 3] = ['*', '?', '['];

/// Indica se o texto contem um coringa ou uma lista.
pub fn is_pattern(spec: &str) -> bool {
    spec.contains(WILDCARDS) || spec.contains(',')
}

fn glob(item: &str) -> Result<Glob, globset::Error> {
    GlobBuilder::new(item)
        .literal_separator(true)
        .backslash_escape(true)
        .build()
}

/// Verifica se o branch casa com algum item, por igualdade ou por glob.
pub fn matches(spec: &str, branch: &str) -> bool {
    spec.split(',').map(str::trim).any(|item| {
        if item.contains(WILDCARDS) {
            glob(item).is_ok_and(|pattern| pattern.compile_matcher().is_match(branch))
        } else {
            !item.is_empty() && item == branch
        }
    })
}

/// Caracteres extras aceitos num padrao do pipeline (coringas do glob).
const PATTERN_CHARS: [char; 5] = ['*', '?', '[', ']', '!'];

/// Conjunto seguro: o branch vira DEPLOYER_BRANCH e entra em scripts, entao so letras ASCII, numeros, `.`, `_`,
/// `/` e `-` (nada de `; | & $ ( )`, crase, aspas ou espacos). Mais as regras do git: sem `-` no inicio, sem `..`,
/// sem `.` no fim, sem parte vazia (`//`, `/` no inicio ou no fim), parte comecando com `.` ou terminando em `.lock`.
fn valid_item(item: &str, extra: &[char]) -> bool {
    !item.starts_with('-')
        && !item.ends_with('.')
        && !item.contains("..")
        && item.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-') || extra.contains(&c)
        })
        && item.split('/').all(|component| {
            !component.is_empty() && !component.starts_with('.') && !component.ends_with(".lock")
        })
}

/// Valida o campo branch do pipeline.
pub fn validate_spec(spec: &str) -> Result<(), String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Ok(());
    }
    if spec.chars().count() > 500 {
        return Err("Branch muito longo (máximo 500 caracteres)".into());
    }
    if spec.split(',').count() > 20 {
        return Err("Use no máximo 20 branches ou padrões, separados por vírgula".into());
    }
    for item in spec.split(',').map(str::trim) {
        if item.is_empty() {
            return Err("Item vazio na lista de branches".into());
        }
        if !valid_item(item, &PATTERN_CHARS) || (item.contains(WILDCARDS) && glob(item).is_err()) {
            return Err(format!(
                "Branch inválido: \"{item}\". Use nomes de branch ou padrões como release/* e feature/**, separados por vírgula"
            ));
        }
    }
    Ok(())
}

/// Valida o nome concreto do branch de uma execucao (manual, rodar de novo ou push): conjunto seguro, ate 255.
pub fn validate_name(name: &str) -> Result<(), String> {
    if name.len() > 255 || is_pattern(name) || !valid_item(name, &[]) {
        return Err(format!("Nome de branch inválido: \"{name}\""));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn casa_nome_exato_padrao_e_lista() {
        for (spec, branch, expected) in [
            ("develop", "develop", true),
            ("develop", "Develop", false),
            ("release/*", "release/1.0", true),
            ("release/*", "release/a/b", false),
            ("release/*", "release", false),
            ("feature/**", "feature/a", true),
            ("feature/**", "feature/a/b", true),
            ("feature/**", "feature", false),
            ("main, release/*", "main", true),
            ("main, release/*", "release/2", true),
            ("main, release/*", "dev", false),
            ("hotfix-?", "hotfix-1", true),
            ("v[0-9]*", "v2.0", true),
            ("", "qualquer", false),
            ("", "", false),
            (" main , release/* ", "release/2", true),
        ] {
            assert_eq!(matches(spec, branch), expected, "{spec:?} x {branch:?}");
        }
    }

    #[test]
    fn is_pattern_reconhece_coringas_e_listas() {
        assert!(!is_pattern("develop"));
        for spec in ["release/*", "a?", "v[0-9]", "a,b"] {
            assert!(is_pattern(spec));
        }
    }

    #[test]
    fn valida_padroes_do_pipeline() {
        for spec in [
            "",
            "develop",
            "release/*",
            "feature/**, main",
            "hotfix-?",
            "v[0-9]*",
            "v[!0-9]*",
            "feature/ABC-12_x.y",
        ] {
            assert_eq!(validate_spec(spec), Ok(()));
        }
        for item in [
            "rel ease",
            "a..b",
            "{a,b}",
            "-x",
            "/x",
            "x/",
            "x.",
            "x.lock",
            "a~1",
            "a:b",
            "a//b",
            ".hidden",
            "foo/.hidden/bar",
            "foo.lock/bar",
            "a\\b",
            "a\tb",
            "a\u{7f}b",
            "a^b",
            "a@{b",
            "[",
            "a;b",
            "$(id)",
            "a|b",
            "a&b",
            "a`b",
            "a'b",
            "a\"b",
            "a>b",
            "ação",
            "release/$X*",
        ] {
            let error = validate_spec(item).unwrap_err();
            let invalid_item = if item == "{a,b}" { "{a" } else { item };
            assert!(error.starts_with(&format!("Branch inválido: \"{invalid_item}\".")));
        }
        for spec in ["main,,dev", "main,"] {
            assert_eq!(
                validate_spec(spec).unwrap_err(),
                "Item vazio na lista de branches"
            );
        }
        assert_eq!(
            validate_spec(&format!("{}x", "x,".repeat(20))).unwrap_err(),
            "Use no máximo 20 branches ou padrões, separados por vírgula"
        );
        assert_eq!(
            validate_spec(&"x".repeat(501)).unwrap_err(),
            "Branch muito longo (máximo 500 caracteres)"
        );
    }

    #[test]
    fn valida_nome_do_branch_real() {
        for name in [
            "release/1.2",
            "feature/ABC-123_x",
            "v1.0.0",
            "a-b",
            &"x".repeat(255),
        ] {
            assert_eq!(validate_name(name), Ok(()), "{name}");
        }
        for name in [
            "",
            "release/*",
            "a,b",
            "a b",
            "a//b",
            ".x",
            "-x",
            "/x",
            "x/",
            "a..b",
            "a;b",
            "$(id)",
            "a|b",
            "a&b",
            "a`b",
            "a\nb",
            "a!b",
            "a[1]",
            "ação",
            &"x".repeat(256),
        ] {
            assert_eq!(
                validate_name(name).unwrap_err(),
                format!("Nome de branch inválido: \"{name}\"")
            );
        }
    }

    #[test]
    fn glob_invalido_gravado_nao_casa() {
        assert!(!matches("[", "x"));
        assert!(matches("[, main", "main"));
    }
}
