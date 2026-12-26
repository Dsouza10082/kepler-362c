//! Shared filtering at the boundaries between tool data, chat and remote context.
pub mod wake;

use regex::Regex;
use std::sync::LazyLock;
pub const REDACTED: &str = "[redacted]";

/// Known credential formats only. Hiding ordinary code would corrupt later edits.
pub fn redact(text: &str) -> String {
    const UPPER: &str = r"(?:(?:[A-Z][A-Z0-9_]*)?(?:SECRET(?:_KEY)?|TOKEN|PASSWORD|PASSWD|_PASS|_PWD|API_?KEY|(?:ACCESS|PRIVATE|ENCRYPTION|MASTER|SIGNING)_KEY|CREDENTIALS?)|PASS)(?:_(?:BASE|SALT|VALUE|PROD|PRODUCTION|DEV|STAGING|TEST|LIVE))?_?\d*";
    const LOWER: &str = r"[a-z][a-zA-Z0-9_.-]*?(?i:secret|token|password|passwd|(?:api|access|private|secret)[_-]?key)|secret|token|password|passwd";
    static KNOWN: LazyLock<[(Regex, &str); 3]> = LazyLock::new(|| {
        [
            (
                r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
                REDACTED,
            ),
            (
                r"(?i:\bbearer\s+[a-z0-9._~+/-]{16,}=*)|\b(?:gh[pousr]_|github_pat_|sk_live_|sk_test_|rk_live_|AKIA|ASIA|AIza|glpat-|xox[abprs]-)[A-Za-z0-9_-]{12,}|\bnpm_[A-Za-z0-9]{36}\b|\bsk-(?:(?:proj|ant|svcacct|admin|or-v1|lf)-[A-Za-z0-9_-]{12,}|(?:[A-Za-z]+-)?[A-Za-z0-9]{20,})|\beyJ[\w-]{10,}\.[\w-]{10,}\.[\w-]{5,}",
                REDACTED,
            ),
            (
                r"(?i)(\bauthorization:\s*basic\s+)[a-z0-9+/]{6,}=*",
                "${1}[redacted]",
            ),
        ]
        .map(|(pattern, new)| (Regex::new(pattern).unwrap(), new))
    });
    // Everything between the name and the end of these is the secret, whatever it looks like.
    static NAMED: LazyLock<Vec<(Regex, bool)>> = LazyLock::new(|| {
        let mut list = vec![
            // The password in the address of a database.
            (r"(://[^/\s:@]*:)([^/\s]+)@", true),
            // Files such as .env, also with the spaces that Google shows in its passwords.
            (
                r#"(?m)((?:^|[\s"'])UPPER=)("[^"\n]*"|'[^'\n]*'|[a-z]{4}(?: [a-z]{4}){3}\b|[^\s"']\S*)"#,
                true,
            ),
            (
                r#"(?m)((?:^|\s)(?:aws_secret_access_key|aws_session_token|\S*_authToken)\s*=\s*)("[^"\n]*"|\S+)"#,
                true,
            ),
            // Assignments in code and in configuration files, where most values are not secrets.
            (
                r#"((?:^|[\s"'.])(?:UPPER|LOWER)\s*=\s*)("[^"\s]*"|'[^'\s]*')"#,
                false,
            ),
            (r#"(?m)^(\s*(?:LOWER)\s*=\s*)([^\s"']+)$"#, false),
            (
                r#"(?m)((?:^|[\s,{])["']?(?:UPPER|LOWER)["']?\s*:\s*)("[^"\s]*"|'[^'\s]*'|[^\s"']+$)"#,
                false,
            ),
        ];
        {
            list.extend([
                // The environment as PowerShell and reg.exe list it, without a = in it.
                (
                    r#"(?m)^(UPPER {2,}| *UPPER +REG_\w+ +|Name +: UPPER *\nValue +: )([^\s"']\S*) *$"#,
                    true,
                ),
                // A narrow table has only one space, as other texts do.
                (r#"(?m)^(UPPER )([^\s"']\S*) *$"#, false),
                // Names as C#, PowerShell and their JSON files write them.
                (
                    r#"((?:^|[\s,{$;(\]])["']?(?:[A-Z][A-Za-z0-9]*)?(?:Password|Secret|Token|ApiKey|AccessKey|PrivateKey|SecretKey)["']?\s*[:=]\s*)("[^"\s$][^"\s]*"|'[^'\s]*')"#,
                    false,
                ),
                // The text that opens a database or an account of Azure.
                (r#"(?i)(;\s*(?:Password|Pwd|AccountKey)\s*=\s*)([^;"'\s]+)"#, true),
                // Select-String puts the file and the number of the line in front.
                (r#"(?m)(:UPPER=)("[^"\n]*"|'[^'\n]*'|[^\s"']\S*)"#, true),
                // A script of PowerShell, as in $env:NAME = "value".
                (
                    r#"(\$(?:\w+:)?(?:UPPER|LOWER)\s*=\s*)("[^"\s$][^"\s]*"|'[^'\s]*')"#,
                    false,
                ),
            ]);
        }
        list.into_iter()
            .map(|(pattern, known)| {
                let pattern = pattern.replace("UPPER", UPPER).replace("LOWER", LOWER);
                (Regex::new(&pattern).unwrap(), known)
            })
            .collect()
    });
    let mut text = text.to_owned();
    for (secret, new) in KNOWN.iter() {
        text = secret.replace_all(&text, *new).into_owned();
    }
    for (field, known) in NAMED.iter() {
        let hide = |found: &regex::Captures<'_>| {
            let (all, name, value) = (&found[0], &found[1], &found[2]);
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''));
            let (value, end) = match quote {
                Some(quote) => (value.trim_matches(quote), String::from(quote)),
                // The quote around the whole assignment, as in docker run -e "NAME=value".
                None => {
                    let short = value.trim_end_matches(['"', '\'']);
                    (short, value[short.len()..].to_owned())
                }
            };
            // Test programs print PASS before the name of a file.
            if name.trim_end() == "PASS" || !hides(value, quote.is_some(), *known) {
                return all.to_owned();
            }
            let start = quote.map(String::from).unwrap_or_default();
            let rest = &all[found.get(2).unwrap().end() - found.get(0).unwrap().start()..];
            format!("{name}{start}{REDACTED}{end}{rest}")
        };
        text = field.replace_all(&text, hide).into_owned();
    }
    text
}

/// Whether the value of a field with such a name is a secret. A number, a reference to a
/// variable, an expression in code and an ordinary word are not.
fn hides(value: &str, quoted: bool, known: bool) -> bool {
    static CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:\$\w+|\$\{.*|\$\(.*|\(.*|`.*|[{<%].*|(?:process|import|os|env|self|this|config|settings|args|req|ctx|Deno|Bun)\..*|true|false|null|None|undefined)[;,]?$").unwrap()
    });
    static EXPRESSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[(\[{<|;,]|^[A-Za-z_]\w*(?:(?:\.|::|->)\w+)+$").unwrap());
    let number = value
        .chars()
        .all(|c| c.is_ascii_digit() || "._-+".contains(c));
    if value.len() < 4
        || value.contains(REDACTED)
        || number && (!known || value.len() < 6)
        || CODE.is_match(value)
    {
        return false;
    }
    if known {
        return true;
    }
    let words = value
        .chars()
        .all(|c| c.is_alphabetic() || "_-./:".contains(c));
    if words {
        return quoted && value.len() >= 12 && value.chars().all(char::is_alphabetic);
    }
    quoted || !EXPRESSION.is_match(value)
}

#[test]
fn hides_credentials_but_not_code() {
    for (text, expected) in [
        ("DB_PASSWORD=hunter2hunter2", "DB_PASSWORD=[redacted]"),
        ("DB_PASSWORD=Xk9$mQ2&v(L", "DB_PASSWORD=[redacted]"),
        ("DB_PASSWORD='$k9$mQ2&vL'", "DB_PASSWORD='[redacted]'"),
        ("DB_PASSWORD=12345678", "DB_PASSWORD=[redacted]"),
        ("JWT_SECRET=a;b;c;d;e", "JWT_SECRET=[redacted]"),
        ("A=1 MYSQL_PWD=x&y$z cmd", "A=1 MYSQL_PWD=[redacted] cmd"),
        (
            "SECRET_KEY = \"abc$def&ghi\"",
            "SECRET_KEY = \"[redacted]\"",
        ),
        ("DB_PASS=\"a b's, c\"\nX=1", "DB_PASS=\"[redacted]\"\nX=1"),
        (
            "EMAIL_PASSWORD=abcd efgh ijkl mnop",
            "EMAIL_PASSWORD=[redacted]",
        ),
        (
            "docker run -e \"PGPASSWORD=hunter2\" db",
            "docker run -e \"PGPASSWORD=[redacted]\" db",
        ),
        (
            "export API_KEY='abcdef123456'",
            "export API_KEY='[redacted]'",
        ),
        (
            "SECRET_KEY = \"django-insecure-1\"",
            "SECRET_KEY = \"[redacted]\"",
        ),
        ("SECRET_KEY_BASE=abcdefabcdef", "SECRET_KEY_BASE=[redacted]"),
        (
            "      POSTGRES_PASSWORD: hunter2hunter2",
            "      POSTGRES_PASSWORD: [redacted]",
        ),
        ("  password: hunter2", "  password: [redacted]"),
        (
            "spring.datasource.password=hunter2",
            "spring.datasource.password=[redacted]",
        ),
        ("password = p@ss!word", "password = [redacted]"),
        ("password: 'hunter2',", "password: '[redacted]',"),
        (
            "//registry.npmjs.org/:_authToken=abcdef-123",
            "//registry.npmjs.org/:_authToken=[redacted]",
        ),
        (
            "aws_secret_access_key = wJalrXUtnFEMI/K7",
            "aws_secret_access_key = [redacted]",
        ),
        (
            "{\"access_token\": \"abcd-efgh1\", \"id\": 3}",
            "{\"access_token\": \"[redacted]\", \"id\": 3}",
        ),
        (
            "{\"clientSecret\":\"abcdefghijklmnop\"}",
            "{\"clientSecret\":\"[redacted]\"}",
        ),
        (
            "postgres://app:s3c@ret@db/x",
            "postgres://app:[redacted]@db/x",
        ),
        (
            "redis://:hunter2@cache:6379",
            "redis://:[redacted]@cache:6379",
        ),
        (
            "Authorization: Bearer abcdefghijklmnop1234",
            "Authorization: [redacted]",
        ),
        (
            "authorization: Basic YWRtaW46eA==",
            "authorization: Basic [redacted]",
        ),
        ("ghp_abcdefghijklmnop1234", "[redacted]"),
        ("npm_abcdefghijklmnopqrstuvwxyz0123456789", "[redacted]"),
        ("key sk-proj-abcd_efgh-ijkl1", "key [redacted]"),
        ("sk-abcdefghijklmnop12345", "[redacted]"),
        (
            "OpenAI(api_key=\"sk-kimi-abcdefghijklmnop12345\")",
            "OpenAI(api_key=\"[redacted]\")",
        ),
        ("sk-lf-1b2c3d4e-0000-1111", "[redacted]"),
        (
            "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----\nafter",
            "[redacted]\nafter",
        ),
        // Only on Windows.
        (
            "EDITOR                         code\nDB_PASSWORD                    hunter2,2\nHF_TOKEN                       hf_abc123  ",
            "EDITOR                         code\nDB_PASSWORD                    [redacted]\nHF_TOKEN                       [redacted]  ",
        ),
        ("API_KEY abc123def", "API_KEY [redacted]"),
        (
            "Name  : API_KEY\nValue : abc123def",
            "Name  : API_KEY\nValue : [redacted]",
        ),
        (
            "    API_KEY    REG_SZ    abc123def",
            "    API_KEY    REG_SZ    [redacted]",
        ),
        (
            "$env:API_KEY = \"abc123def\"; $dbPassword='hunter2'",
            "$env:API_KEY = \"[redacted]\"; $dbPassword='[redacted]'",
        ),
        (
            "$Password = \"hunter2\"; new { ClientSecret = \"abc123def\" }",
            "$Password = \"[redacted]\"; new { ClientSecret = \"[redacted]\" }",
        ),
        (
            "  \"SmtpPassword\": \"hunter2\",",
            "  \"SmtpPassword\": \"[redacted]\",",
        ),
        (
            "\"Server=db;User Id=app;Password=hunter;Encrypt=True\"",
            "\"Server=db;User Id=app;Password=[redacted];Encrypt=True\"",
        ),
        (
            "AccountName=x;AccountKey=Eby8vdM02xNO==;EndpointSuffix=core",
            "AccountName=x;AccountKey=[redacted];EndpointSuffix=core",
        ),
        (
            "app\\.env:3:API_KEY=abc123def",
            "app\\.env:3:API_KEY=[redacted]",
        ),
    ] {
        assert_eq!(redact(text), expected);
        assert_eq!(redact(expected), expected);
    }
    for text in [
        "SECRET_KEY = os.environ[\"SECRET_KEY\"]",
        "SECRET_KEY = settings.SECRET_KEY",
        "const API_KEY = process.env.API_KEY;",
        "const API_KEY=process.env.API_KEY;",
        "export const SET_TOKEN = 'SET_TOKEN';",
        "RESET_PASSWORD: '/reset-password',",
        "const JWT_SECRET = process.env.JWT_SECRET!;",
        "PASSWORD_LABEL = \"Digite sua senha\"",
        "API_KEY=<your-api-key>",
        "TOKEN=\"$TOKEN\"",
        "interface Env { API_KEY: string }",
        "<Foo API_KEY={config.apiKey} />",
        "BYPASS=1234567",
        "MAX_TOKEN                      4096",
        "PASS src/base64.test.ts\nPASS  tests/v1/login.test.js",
        "PASSWORD required\n  API_KEY    VARCHAR(64),\n  API_KEY TEXT NOT NULL",
        "$env:API_KEY = $key; $token = \"$env:TOKEN\"; $password = Read-Host",
        "public string Password { get; set; } = \"\";",
        "Password = \"Senha\", Token = \"$token\", ApiKey = Configuration[\"ApiKey\"]",
        "x;Password=$password;y",
        "TOKEN_LIMIT = 100000",
        "TOKEN=$(cat token)",
        "DB_PASSWORD=${DB_PASSWORD}",
        "DATABASE_URL=postgres://$USER:$PASSWORD@db/x",
        "let token = parser.next_token();",
        "token = form.token2",
        "password: string;",
        "password: str = Field(min_length=8)",
        "token: Option<String>,",
        "password: form.password",
        "  password: Senha",
        "\"forgotPassword\": \"Esqueci minha senha\"",
        "{\"password\": \"Senha\"}",
        "GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}",
        "MAX_TOKENS = 100000",
        "MAX_TOKEN=4096",
        "API_KEY=$1",
        "const TOKENS: usize = 4096;",
        "version: process.env.npm_package_version,",
        "echo \"$npm_lifecycle_event\" $npm_config_user_agent",
        ".sk-folding-cube-item, .sk-circle-fade-dot { margin: 0 }",
        "sk-placeholder-animation-container task-management-and-notifications-service",
        "https://example.com/a?b=c",
        "http://localhost:3000/a@b",
        "commit 898a76a1b2c3d4e5f60718293a4b5c6d7e8f9012",
    ] {
        assert_eq!(redact(text), text);
    }
}
