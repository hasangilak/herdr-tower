//! What an answer to a decision does that can't be taken back (`does` on
//! the wire): `merge`, `deploy`, `delete`, `spend`, `secrets`; `unsure`
//! alone when none of them is found. It is never empty: that no word was
//! found doesn't make an answer harmless, and no list of words can.
//!
//! The five where a word says so: the verb of the sentence that asks, of an
//! option or of what choosing it sends, the command a permission would run,
//! the category the tower raised it under, a merge's base. It can be a thing
//! after all ("Drop shadow"): an app says "may delete". Never the rule that sent it to the user (`why` of a question):
//! that one is careful on purpose, and says "it deploys or releases" of a
//! question that only reads production.

use crate::decisions::{Decision, Kind, Opt};

/// Verbs, as a sentence that asks says them ("Delete the old runs?", "OK to deploy?").
const VERBS: &[(&str, &[&str])] = &[
    ("merge", &["merge"]),
    ("deploy", &["deploy", "redeploy", "release", "publish", "ship"]),
    ("delete", &["delete", "remove", "drop", "wipe", "erase", "destroy", "truncate", "overwrite", "purge", "discard"]),
    ("spend", &["buy", "pay", "purchase", "spend", "refund", "subscribe"]),
];
/// The same in German: "löschen" ends its clause, "lösche" leads it, "gelöscht" stands before "werden".
const VERBS_DE: &[(&str, &[[&str; 3]])] = &[
    ("merge", &[["mergen", "", "gemergt"], ["zusammenführen", "", "zusammengeführt"]]),
    ("deploy", &[["deployen", "deploye", "deployt"], ["veröffentlichen", "veröffentliche", "veröffentlicht"], ["ausrollen", "", "ausgerollt"]]),
    (
        "delete",
        &[["löschen", "lösche", "gelöscht"], ["entfernen", "entferne", "entfernt"], ["verwerfen", "verwirf", "verworfen"], ["überschreiben", "überschreibe", "überschrieben"]],
    ),
    ("spend", &[["bezahlen", "bezahle", "bezahlt"], ["kaufen", "kaufe", "gekauft"]]),
];
/// The words before a verb that asks ("should I delete", "and then deploy"):
/// after any other word it is a thing ("the release notes", "a delete button").
const BEFORE: &[&str] = &[
    "to", "i", "we", "you", "and", "or", "then", "now", "also", "just", "yes", "please", "should", "und", "oder", "dann", "danach", "jetzt", "ja", "bitte", "ich",
];

/// Verbs that make, show, move or end a secret, when one follows ("Rotate the API token?").
const HANDLES: &[&str] = &[
    "create", "make", "generate", "add", "set", "store", "save", "put", "paste", "enter", "type", "copy", "move", "share", "send", "show", "print", "upload", "change", "replace", "rotate", "reset",
    "renew", "revoke", "delete", "remove", "drop",
];
const HANDLES_DE: &[&str] = &[
    "erstellen", "anlegen", "speichern", "eintragen", "einfügen", "kopieren", "teilen", "schicken", "verschicken", "senden", "zeigen", "ändern", "ersetzen", "erneuern", "widerrufen",
    "zurücksetzen", "löschen", "entfernen",
];
/// What may come after the name of a secret. After anything else it is a
/// thing ("a password field", "the token limit").
const AFTER: &[&str] = &["in", "into", "to", "from", "for", "on", "at", "of", "with", "by", "and", "or", "here", "there", "now", "again", "first", "value", "values", "today", "instead"];

/// Whether `words` name a secret: a password, a token, a key.
fn names_secret(words: &[&str]) -> bool {
    words.iter().enumerate().any(|(i, w)| {
        let one = matches!(*w, "secret" | "secrets" | "password" | "passwords" | "credential" | "credentials" | "token" | "tokens" | "api-key" | "api-keys");
        let key = matches!(*w, "key" | "keys") && i > 0 && matches!(words[i - 1], "api" | "access" | "private" | "secret" | "signing");
        (one || key) && words.get(i + 1).is_none_or(|next| AFTER.contains(next))
    })
}

/// A file that holds secrets, by its name: `.env`, `.env.local`, a private key.
fn holds_secrets(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let example = ["example", "sample", "template"].iter().any(|e| name.contains(e));
    !example && (name == ".env" || name.starts_with(".env.") || name.ends_with(".pem") || matches!(name, "id_rsa" | "id_ed25519" | ".netrc" | ".npmrc"))
}

/// What an answer to `d` does, in the order above; never empty.
pub fn does(d: &Decision) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = vec![];
    let mut add = |word: &'static str| {
        if !out.contains(&word) {
            out.push(word);
        }
    };
    match d.kind {
        Kind::Merge => {
            add("merge");
            if d.prs.iter().any(|p| crate::prs::is_prod(&p.base)) {
                add("deploy");
            }
            return out;
        }
        // The category it was raised under ("money", "deploy").
        Kind::Choice | Kind::Raised => category(&d.why).into_iter().for_each(&mut add),
        _ => {}
    }
    asked(&d.title).into_iter().for_each(&mut add);
    // (A failed task's are the tower's own: "Drop it" gives the task up.)
    for o in d.options.iter().filter(|_| d.kind != Kind::Failed) {
        said(o).iter().flat_map(|s| verbs(s)).for_each(&mut add);
    }
    if let Some(run) = &d.run {
        command(&run.command).into_iter().for_each(&mut add);
    }
    out.sort_by_key(|w| ["merge", "deploy", "delete", "spend", "secrets"].iter().position(|o| o == w));
    if out.is_empty() {
        out.push("unsure");
    }
    out
}

/// Whether the user is asked about `d` every time, however lately they said
/// yes to just that: a merge, a deploy, a deletion, data, secrets, money, and
/// whatever could be one of them. Read widely, unlike `does`: in all it says,
/// its detail and its answers too, wherever the word stands, and in any
/// category but those known to be harmless. A word too many costs a card.
pub fn each_time(d: &Decision) -> bool {
    /// How such a word begins.
    const STEMS: &[&str] = &[
        "merg", "deploy", "redeploy", "releas", "publish", "ship", "promot", "rollout", "rollback", "production", "delet", "remov", "eras", "destroy", "truncat", "overwrit", "purg", "discard",
        "clear", "clean", "wipe", "wiping", "drop", "push", "forc", "send", "sent", "prun", "reset", "revert", "restor", "replac", "migrat", "backup", "databas", "dataset", "schema", "secret", "password", "passphras", "credential", "token", "apikey",
        "certificat", "permission", "purchas", "spend", "refund", "subscri", "billing", "invoic", "payment", "price", "pricing", "quota", "money", "budget", "charg", "customer", "lösch",
        "entfern", "verwerf", "überschreib", "zurücksetz", "veröffentlich", "ausroll", "zusammenführ", "passwort", "passwört", "zugang", "schlüssel", "geheim", "daten", "bezahl", "kauf",
        "kosten", "rechnung", "geld",
    ];
    /// Those that are a word of their own only ("live", not "lively").
    const WORDS: &[&str] = &[
        "prod", "live", "data", "db", "sql", "table", "tables", "rm", "key", "keys", "env", "pay", "pays", "paid", "paying", "buy", "buys", "buying", "bought", "cost", "costs", "card", "email", "emails", "users",
    ];
    const HARMLESS: &[&str] = &["design", "waiting", "question", "blocked", "failed", "review", ""];
    let says = |t: &str| t.contains(['$', '€', '£']) || t.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| WORDS.contains(&w) || STEMS.iter().any(|s| w.starts_with(s)));
    !HARMLESS.contains(&d.why.trim().to_lowercase().as_str())
        || does(d) != ["unsure"]
        || crate::decisions::account_cause(&d.title, d.read()).is_some()
        || [d.title.as_str(), &d.detail, d.read()].into_iter().chain(d.options.iter().flat_map(|o| said(o).into_iter().chain([o.why.as_str()]))).any(says)
}

/// All an option says: its label, the words sent when it is chosen, and
/// what it picks in the session's dialog when that is called something else.
fn said(o: &Opt) -> Vec<&str> {
    let sent = o.answers.as_array().into_iter().flatten().filter_map(|a| a["choice"]["other"].as_str());
    [o.label.as_str(), &o.text, &o.picks].into_iter().chain(sent).collect()
}

/// `tower raise`'s categories that say what it does (the others: `data`, `design`, …).
fn category(why: &str) -> Option<&'static str> {
    match why.trim() {
        "merge" => Some("merge"),
        "deploy" => Some("deploy"),
        "delete" => Some("delete"),
        "money" => Some("spend"),
        "secrets" => Some("secrets"),
        _ => None,
    }
}

/// The verbs of the sentences that ask (all of it when none has a question mark).
fn asked(title: &str) -> Vec<&'static str> {
    let ask: Vec<&str> = sentences(title).into_iter().filter(|s| s.trim_end().ends_with('?')).collect();
    if ask.is_empty() { verbs(title) } else { ask.into_iter().flat_map(verbs).collect() }
}

/// Its sentences. A dot inside a word ends none ("v1.3").
fn sentences(text: &str) -> Vec<&str> {
    let (mut out, mut from) = (vec![], 0);
    for (i, c) in text.char_indices() {
        let end = i + c.len_utf8();
        if matches!(c, '?' | '!' | '\n') || (c == '.' && text[end..].chars().next().is_none_or(char::is_whitespace)) {
            out.push(&text[from..end]);
            from = end;
        }
    }
    out.push(&text[from..]);
    out
}

/// The verbs of all of it, as an order or a question says them.
fn verbs(text: &str) -> Vec<&'static str> {
    let text = text.to_lowercase();
    let mut out = vec![];
    // Each clause ("Still waiting: delete the tag", "Keep one · Delete the rest") starts afresh.
    for clause in sentences(&text).into_iter().flat_map(|s| s.split([':', ';', ',', '(', '–', '—', '·'])) {
        let words: Vec<&str> = clause.split(|c: char| !c.is_alphanumeric() && c != '-').filter(|w| !w.is_empty()).collect();
        for (i, w) in words.iter().enumerate() {
            let leads = i == 0 || BEFORE.contains(&words[i - 1]);
            let next = words.get(i + 1).copied();
            let ends = next.is_none_or(|n| matches!(n, "und" | "oder"));
            if leads {
                out.extend(VERBS.iter().filter(|(_, verbs)| verbs.contains(w)).map(|(word, _)| *word));
            }
            let german = |[end, lead, done]: &[&str; 3]| ((ends || i == 0) && w == end) || (leads && w == lead) || (next == Some("werden") && w == done);
            out.extend(VERBS_DE.iter().filter(|(_, verbs)| verbs.iter().any(german)).map(|(word, _)| *word));
            let secret = |w: &&str| matches!(*w, "passwort" | "passwörter" | "zugangsdaten" | "token" | "tokens" | "api-schlüssel" | "geheimnis" | "geheimnisse");
            if (leads && HANDLES.contains(w) && names_secret(&words[i + 1..])) || (ends && HANDLES_DE.contains(w) && words[..i].iter().any(secret)) {
                out.push("secrets");
            }
        }
    }
    out
}

/// What a shell command does: only the plain cases.
fn command(run: &str) -> Vec<&'static str> {
    let words: Vec<&str> = run.split(|c: char| c.is_whitespace() || ";&|()`\"'".contains(c)).filter(|w| !w.is_empty()).collect();
    let pair = |a: &str, b: &str| words.windows(2).any(|w| w[0] == a && w[1] == b);
    let mut out = vec![];
    if words.windows(3).any(|w| w == ["gh", "pr", "merge"]) {
        out.push("merge");
    }
    if words.contains(&"--prod") || pair("vercel", "deploy") || pair("terraform", "apply") || pair("npm", "publish") || pair("cargo", "publish") {
        out.push("deploy");
    }
    if words.iter().any(|w| matches!(*w, "rm" | "rmdir" | "unlink" | "shred" | "trash" | "truncate" | "dropdb")) || pair("terraform", "destroy") || pair("git", "clean") {
        out.push("delete");
    }
    let vault = ["get-secret-value", "put-secret-value", "create-secret", "update-secret", "delete-secret", "find-generic-password"];
    if words.iter().any(|w| holds_secrets(w) || vault.contains(w)) || pair("secret", "set") || ["add", "rm", "pull"].iter().any(|v| pair("env", v)) {
        out.push("secrets");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_verb_that_asks_says_what_the_answer_does() {
        for (title, does) in [
            ("Delete the 3 old training checkpoints (41 GB)?", vec!["delete"]),
            ("Still waiting on your answer: delete the test image and its outputs?", vec!["delete"]),
            ("The build is green. OK to deploy it, or wait for the review?", vec!["deploy"]),
            ("Should I merge and then deploy?", vec!["merge", "deploy"]),
            // A thing, not what is asked.
            ("Should the delete button be red?", vec![]),
            ("Put this in the release notes?", vec![]),
            ("Look up the opening hours on production first (read-only)?", vec![]),
            // What something else does.
            ("A second print would show whether thick paper makes it drop commas.", vec![]),
            // Said on the way to the question.
            ("We could delete the cache. Which database should keep the log?", vec![]),
        ] {
            assert_eq!(asked(title), does, "{title}");
        }
    }

    #[test]
    fn a_secret_is_named_when_the_answer_makes_shows_moves_or_ends_one() {
        for title in [
            "Rotate the API token?",
            "Create an API key in the shop's console, then tell the api session?",
            "Should I paste the password into the form?",
            "OK to store the signing key in dev?",
            "Send the customer the access keys again?",
        ] {
            assert_eq!(asked(title), vec!["secrets"], "{title}");
        }
        assert_eq!(asked("Delete the old credentials?"), vec!["delete", "secrets"]);
        for title in ["Add a password field to the sign-in page?", "Set the token limit to 4,000?", "Which page should explain secrets?", "Add a key for dark mode?", "Show the tokens used per answer?"] {
            assert_eq!(asked(title), Vec::<&str>::new(), "{title}");
        }
        for run in ["cat .env", "cp apps/shop/.env.local /tmp/", "gh secret set SHOP_KEY", "vercel env pull", "aws secretsmanager get-secret-value --secret-id shop", "cat ~/.ssh/id_ed25519"] {
            assert_eq!(command(run), vec!["secrets"], "{run}");
        }
        for run in ["cat .env.example", "env | sort", "vercel env ls", "gh secret list", "ls environments"] {
            assert_eq!(command(run), Vec::<&str>::new(), "{run}");
        }
    }

    #[test]
    fn a_command_and_a_category_say_it_too_but_not_a_rules_reason() {
        assert_eq!(command("cd out && rm -rf old-runs"), vec!["delete"]);
        assert_eq!(command("npm run confirm -- --format"), Vec::<&str>::new());
        assert_eq!(command("vercel --prod --yes"), vec!["deploy"]);
        assert_eq!(command("gh pr merge 12 --squash"), vec!["merge"]);
        assert_eq!((category("money"), category("secrets"), category("design")), (Some("spend"), Some("secrets"), None));
        assert_eq!(category("it deletes or overwrites"), None);
    }

    fn card(kind: Kind, title: &str, options: Vec<Opt>) -> Decision {
        Decision { kind, title: title.into(), options, ..Default::default() }
    }
    fn option(label: &str) -> Opt {
        Opt { label: label.into(), ..Default::default() }
    }

    /// That no word was found is said, whatever the card: nobody can take it for harmless.
    #[test]
    fn it_is_never_empty() {
        for kind in [Kind::Permission, Kind::Question, Kind::Merge, Kind::Choice, Kind::Failed, Kind::Raised, Kind::Blocked] {
            assert!(!does(&card(kind, "", vec![])).is_empty(), "{kind:?}");
        }
        for title in ["Which colour for the shelf labels?", "Run the tests?", "Should the mailing list stay?", "Welche Farbe soll raus?", "Should I nuke the cache?"] {
            assert_eq!(does(&card(Kind::Question, title, vec![option("Yes"), option("No")])), vec!["unsure"], "{title}");
        }
        let run = |c: &str| does(&Decision { run: Some(crate::decisions::Run { command: c.into(), whole: true, ..Default::default() }), ..card(Kind::Permission, "Allow Bash?", vec![]) });
        for c in ["git status", "npm test", "pytest --basetemp results", "sort -uo members.csv members.csv"] {
            assert_eq!(run(c), vec!["unsure"], "{c}");
        }
        // A word that was found stands alone.
        assert_eq!((run("npm test; dropdb shop"), run("trash old-runs")), (vec!["delete"], vec!["delete"]));
        assert_eq!(does(&card(Kind::Raised, "Delete the old runs?", vec![])), vec!["delete"]);
    }

    #[test]
    fn a_german_sentence_says_it_too() {
        for (title, does) in [
            ("Soll ich die alten Läufe löschen?", vec!["delete"]),
            ("Soll ich die alten Läufe löschen oder behalten?", vec!["delete"]),
            ("Sollen die alten Läufe gelöscht werden?", vec!["delete"]),
            ("Alles ist grün. Soll ich mergen und dann veröffentlichen?", vec!["merge", "deploy"]),
            ("Soll ich die Rechnung bezahlen?", vec!["spend"]),
            ("Soll ich das Passwort ändern?", vec!["secrets"]),
            // A thing, not what is asked.
            ("Soll der Knopf zum Löschen rot sein?", vec![]),
            ("Soll ich ein Passwort-Feld anlegen?", vec![]),
            ("Ist die Datei schon gelöscht?", vec![]),
        ] {
            assert_eq!(asked(title), does, "{title}");
        }
        assert_eq!(verbs("Ja, und lösche danach die alte Tabelle."), vec!["delete"]);
    }

    /// An answer is read to its end, and as it is sent, not only as it is called.
    #[test]
    fn an_option_is_read_whole_and_as_it_is_sent() {
        let of = |o: Opt| does(&card(Kind::Question, "How should it go on?", vec![option("Wait"), o]));
        assert_eq!(of(option("Try once more · Delete them now")), vec!["delete"]);
        assert_eq!(of(option("Keep v1.3. Delete the rest")), vec!["delete"]);
        assert_eq!(of(option("Publish v1.3")), vec!["deploy"]);
        assert_eq!(of(option("Leave them, do not delete anything")), vec!["unsure"]);
        let sends = "Yes, run them, then drop the old orders table and deploy to production.";
        assert_eq!(of(Opt { answers: serde_json::json!([{ "tab": 0, "choice": { "other": sends } }]), ..option("Yes") }), vec!["deploy", "delete"]);
        assert_eq!(of(Opt { text: "Merge it, please.".into(), ..option("Yes") }), vec!["merge"]);
        // The tower gives the task up: nothing is dropped.
        assert_eq!(does(&card(Kind::Failed, "The report failed twice", vec![option("Try again"), option("Drop it")])), vec!["unsure"]);

        // "None" picks "Delete the page" in the session's dialog.
        use crate::questions::{Opt as O, QuestionSet, Rec, Tab, TabRecs};
        let own = ["Settings", "Delete the page"].map(|l| O { label: l.into(), ..Default::default() }).to_vec();
        let rec = |label: &str, n: usize| Rec { label: label.into(), choice: serde_json::json!(n), ..Default::default() };
        let set = QuestionSet {
            kind: "claude-ask".into(),
            tabs: vec![Tab { question: "Which title for the page?".into(), options: own, ..Default::default() }],
            recommendations: Some(vec![TabRecs { tab: 0, options: vec![rec("Settings", 0), rec("None", 1)] }]),
            ..Default::default()
        };
        let options = crate::decisions::options_of(&set);
        assert_eq!(options.iter().map(|o| o.picks.as_str()).collect::<Vec<_>>(), ["", "Delete the page"]);
        assert_eq!(does(&card(Kind::Question, "Which title for the page?", options)), vec!["delete"]);
    }
}
