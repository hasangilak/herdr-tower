//! What an answer to a decision does that can't be taken back (`does` on
//! the wire): `merge`, `deploy`, `delete`, `spend`, `secrets`.
//!
//! Only what is certain: the verb of the sentence that asks, the command a
//! permission would run, the category the tower raised it under, a merge's
//! base. Never the rule that sent it to the user (`why` of a question):
//! that one is careful on purpose, and says "it deploys or releases" of a
//! question that only reads production.

use crate::decisions::{Decision, Kind};

/// Verbs, as a sentence that asks says them ("Delete the old runs?", "OK to deploy?").
const VERBS: &[(&str, &[&str])] = &[
    ("merge", &["merge"]),
    ("deploy", &["deploy", "redeploy", "release", "publish", "ship"]),
    ("delete", &["delete", "remove", "drop", "wipe", "erase", "destroy", "truncate", "overwrite", "purge", "discard"]),
    ("spend", &["buy", "pay", "purchase", "spend", "refund", "subscribe"]),
];
/// The words before a verb that asks ("should I delete", "and then deploy"):
/// after any other word it is a thing ("the release notes", "a delete button").
const BEFORE: &[&str] = &["to", "i", "we", "you", "and", "or", "then", "now", "also", "just", "yes", "please", "should", "not"];

/// Verbs that make, show, move or end a secret, when one follows ("Rotate the API token?").
const HANDLES: &[&str] = &[
    "create", "make", "generate", "add", "set", "store", "save", "put", "paste", "enter", "type", "copy", "move", "share", "send", "show", "print", "upload", "change", "replace", "rotate", "reset",
    "renew", "revoke", "delete", "remove", "drop",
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

/// What an answer to `d` does, in the order above.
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
    if let Some(run) = &d.run {
        command(&run.command).into_iter().for_each(&mut add);
    }
    out.sort_by_key(|w| ["merge", "deploy", "delete", "spend", "secrets"].iter().position(|o| o == w));
    out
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
    let title = title.to_lowercase();
    let mut out = vec![];
    let sentences: Vec<&str> = title.split_inclusive(['?', '.', '!', '\n']).filter(|s| s.trim_end().ends_with('?')).collect();
    for s in if sentences.is_empty() { vec![title.as_str()] } else { sentences } {
        // Each clause ("Still waiting: delete the tag") starts afresh.
        for clause in s.split([':', ';', ',', '(', '–', '—']) {
            let words: Vec<&str> = clause.split(|c: char| !c.is_alphanumeric() && c != '-').filter(|w| !w.is_empty()).collect();
            for (i, w) in words.iter().enumerate() {
                if i > 0 && !BEFORE.contains(&words[i - 1]) {
                    continue;
                }
                out.extend(VERBS.iter().filter(|(_, verbs)| verbs.contains(w)).map(|(word, _)| *word));
                if HANDLES.contains(w) && names_secret(&words[i + 1..]) {
                    out.push("secrets");
                }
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
    if words.iter().any(|w| matches!(*w, "rm" | "rmdir" | "unlink" | "shred")) || pair("terraform", "destroy") || pair("git", "clean") {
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
            ("Measure the start times on production again (read-only)?", vec![]),
            // What something else does.
            ("A rerun would show whether a full transcript still makes it drop objects.", vec![]),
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
}
