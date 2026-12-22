//! What an answer to a decision does that can't be taken back (`does` on
//! the wire): `merge`, `deploy`, `delete`, `spend`, `secrets`, `unsure`.
//!
//! The first five only when it is certain: the verb of the sentence that
//! asks or of an option, the command a permission would run, the category
//! the tower raised it under, a merge's base. Never the rule that sent it to
//! the user (`why` of a question): that one is careful on purpose, and says
//! "it deploys or releases" of a question that only reads production.
//!
//! An empty list is a promise: no answer on the card does something that
//! can't be taken back, and the phone offers its answers in a notification.
//! So it isn't what is left when no bad word was found, but a card of a
//! shape known to be harmless (`harmless`): a command that only looks, tests
//! or builds; a question of wording or design; "Run the tests?". All of
//! another shape, in another language than English and German, or with a word
//! that may be more, is `unsure`: that costs the user a tap.

use crate::decisions::{Decision, Kind};

/// Verbs, as a sentence that asks says them ("Delete the old runs?", "OK to deploy?").
const VERBS: &[(&str, &[&str])] = &[
    ("merge", &["merge"]),
    ("deploy", &["deploy", "redeploy", "release", "publish", "ship"]),
    ("delete", &["delete", "remove", "drop", "wipe", "erase", "destroy", "truncate", "overwrite", "purge", "discard"]),
    ("spend", &["buy", "pay", "purchase", "spend", "refund", "subscribe"]),
];
/// The same in German, where the verb ends its clause ("Soll ich die alten Läufe löschen?").
const VERBS_DE: &[(&str, &[&str])] = &[
    ("merge", &["mergen", "zusammenführen"]),
    ("deploy", &["veröffentlichen", "ausrollen", "deployen"]),
    ("delete", &["löschen", "entfernen", "verwerfen", "überschreiben"]),
    ("spend", &["bezahlen", "kaufen"]),
];
/// The words before a verb that asks ("should I delete", "and then deploy"):
/// after any other word it is a thing ("the release notes", "a delete button").
const BEFORE: &[&str] = &["to", "i", "we", "you", "and", "or", "then", "now", "also", "just", "yes", "please", "should", "not"];

/// Verbs that make, show, move or end a secret, when one follows ("Rotate the API token?").
const HANDLES: &[&str] = &[
    "create", "make", "generate", "add", "set", "store", "save", "put", "paste", "enter", "type", "copy", "move", "share", "send", "show",
    "print", "upload", "change", "replace", "rotate", "reset", "renew", "revoke", "delete", "remove", "drop",
];
/// What may come after the name of a secret. After anything else it is a
/// thing ("a password field", "the token limit").
const AFTER: &[&str] = &[
    "in", "into", "to", "from", "for", "on", "at", "of", "with", "by", "and", "or", "here", "there", "now", "again", "first", "value",
    "values", "today", "instead",
];

/// Whether `words` name a secret: a password, a token, a key.
fn names_secret(words: &[&str]) -> bool {
    words.iter().enumerate().any(|(i, w)| {
        let one = matches!(
            *w,
            "secret" | "secrets" | "password" | "passwords" | "credential" | "credentials" | "token" | "tokens" | "api-key" | "api-keys"
        );
        let key = matches!(*w, "key" | "keys") && i > 0 && matches!(words[i - 1], "api" | "access" | "private" | "secret" | "signing");
        (one || key) && words.get(i + 1).is_none_or(|next| AFTER.contains(next))
    })
}

/// A file that holds secrets, by its name: `.env`, `.env.local`, a private key.
fn holds_secrets(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let example = ["example", "sample", "template"].iter().any(|e| name.contains(e));
    !example
        && (name == ".env"
            || name.starts_with(".env.")
            || name.ends_with(".pem")
            || matches!(name, "id_rsa" | "id_ed25519" | ".netrc" | ".npmrc"))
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
    for o in &d.options {
        asked(&o.label).into_iter().for_each(&mut add);
    }
    if let Some(run) = &d.run {
        command(&run.command).into_iter().for_each(&mut add);
    }
    out.sort_by_key(|w| ["merge", "deploy", "delete", "spend", "secrets"].iter().position(|o| o == w));
    if out.is_empty() && !harmless(d) {
        out.push("unsure");
    }
    out
}

/// Whether no answer to `d` can do something that can't be taken back, as far as anyone can tell from its words.
fn harmless(d: &Decision) -> bool {
    match d.kind {
        Kind::Permission => {
            d.run.as_ref().is_some_and(|r| r.whole && only_looks(&r.command)) && d.options.iter().all(|o| plain(&o.label) && quiet(&o.why))
        }
        Kind::Question | Kind::Choice | Kind::Raised => {
            // (With several questions the card has the words of one of them.)
            let raised = d.kind != Kind::Question;
            if d.tabs > 1 || (raised && !matches!(d.why.trim(), "design" | "waiting")) {
                return false;
            }
            // What it is about may say what a "Yes" sets off.
            let about = if d.full.is_empty() { &d.detail } else { &d.full };
            let Some(shape) = shape(&d.title) else { return false };
            let german = words(&d.title).iter().any(|w| {
                matches!(w.as_str(), "der" | "die" | "das" | "den" | "ein" | "eine" | "ich" | "soll" | "sollen" | "wie")
                    || w.starts_with("welche")
            });
            words(about).iter().all(|w| !acts(w))
                && d.options
                    .iter()
                    .all(|o| (plain(&o.label) || (shape == Shape::Value && value(&o.label, german))) && quiet(&o.why) && quiet(&o.text))
        }
        _ => false,
    }
}

/// A harmless question: what an answer to it is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shape {
    /// A name, a colour, one of two layouts: any words, as long as they are `quiet`.
    Value,
    /// Yes or no, to a look, a test or a build.
    YesNo,
}

fn words(text: &str) -> Vec<String> {
    let text = text.to_lowercase().replace('’', "'");
    text.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '\'')
        .map(|w| w.trim_matches(['-', '\'']).to_string())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Beginnings of words that do something for good, in English and German. One too many costs a tap.
const ACTS: &[&str] = &[
    "delet",
    "remov",
    "drop",
    "wip",
    "eras",
    "destroy",
    "truncat",
    "overwrit",
    "purg",
    "discard",
    "clear",
    "clean",
    "empt",
    "reset",
    "nuk",
    "trash",
    "toss",
    "throw",
    "thrown",
    "rid",
    "prun",
    "uninstall",
    "revok",
    "cancel",
    "clos",
    "terminat",
    "expir",
    "deploy",
    "redeploy",
    "releas",
    "publish",
    "ship",
    "launch",
    "roll",
    "promot",
    "push",
    "merg",
    "rebas",
    "migrat",
    "appl",
    "upload",
    "submit",
    "send",
    "sent",
    "announc",
    "invit",
    "shar",
    "buy",
    "bought",
    "pay",
    "paid",
    "purchas",
    "spend",
    "refund",
    "subscri",
    "charg",
    "cost",
    "rent",
    "upgrad",
    "kill",
    "stop",
    "restart",
    "shut",
    "disabl",
    "revert",
    "restor",
    "replac",
    "transfer",
    "grant",
    "rotat",
    "password",
    "secret",
    "credential",
    "token",
    "gone",
    "lose",
    "loss",
    "irrevers",
    "forever",
    "permanent",
    "sudo",
    "forc",
    "install",
    "lösch",
    "gelösch",
    "entfern",
    "leer",
    "verwerf",
    "verworf",
    "weg",
    "zurücksetz",
    "zurückgesetz",
    "überschreib",
    "überschrieb",
    "vernicht",
    "bereinig",
    "aufräum",
    "aufgeräum",
    "ausroll",
    "ausgeroll",
    "veröffentl",
    "freischalt",
    "freigeb",
    "einspiel",
    "zusammenführ",
    "gemerg",
    "gepush",
    "bezahl",
    "kauf",
    "gekauf",
    "bestell",
    "kündig",
    "gekündig",
    "abschalt",
    "ausschalt",
    "abbrech",
    "schließ",
    "schick",
    "verschick",
    "verschenk",
    "hochlad",
    "kosten",
    "passwort",
    "passwört",
    "geheim",
    "schlüssel",
    "zugangsdat",
    "anwend",
    "ersetz",
    "beend",
    "umstell",
];
/// Words for where or for whom something can't be taken back.
const PLACES: &[&str] = &[
    "live",
    "online",
    "prod",
    "production",
    "produktion",
    "produktiv",
    "customer",
    "customers",
    "customer's",
    "customers'",
    "kunde",
    "kunden",
    "visitor",
    "visitors",
    "users",
    "everyone",
    "everybody",
    "public",
    "öffentlich",
    "main",
    "master",
    "branch",
    "branches",
    "server",
    "servers",
    "account",
    "accounts",
    "konto",
    "database",
    "databases",
    "db",
    "datenbank",
    "data",
    "daten",
    "backup",
    "backups",
    "billing",
    "invoice",
    "rechnung",
    "money",
    "geld",
    "price",
    "prices",
    "preis",
    "preise",
    "dollar",
    "dollars",
    "euro",
    "euros",
    "month",
    "monat",
    "year",
    "jahr",
    "abo",
    "mail",
    "mails",
    "email",
    "emails",
    "newsletter",
    "script",
    "skript",
    "command",
    "befehl",
    "pr",
    "prs",
    "pull",
    "issue",
    "ticket",
    "key",
    "keys",
    "domain",
    "gpu",
];

fn acts(w: &str) -> bool {
    ACTS.iter().any(|a| w.starts_with(a)) || matches!(w, "zahlen" | "buchen" | "senden")
}

/// What is asked about in a question of wording or design.
const DESIGN: &[&str] = &[
    "colour",
    "colours",
    "color",
    "colors",
    "name",
    "names",
    "title",
    "titles",
    "label",
    "labels",
    "wording",
    "word",
    "words",
    "heading",
    "headings",
    "headline",
    "icon",
    "icons",
    "font",
    "fonts",
    "layout",
    "layouts",
    "style",
    "format",
    "text",
    "sentence",
    "phrase",
    "design",
    "spelling",
    "tone",
    "theme",
    "shape",
    "caption",
    "farbe",
    "farben",
    "titel",
    "überschrift",
    "beschriftung",
    "wortlaut",
    "wort",
    "schrift",
    "schriftart",
    "symbol",
    "stil",
];
/// The parts of a screen. ("Which list?" may be one of addresses: these alone don't make a question of design.)
const PARTS: &[&str] = &[
    "button",
    "buttons",
    "menu",
    "tab",
    "tabs",
    "sidebar",
    "list",
    "grid",
    "dialog",
    "header",
    "footer",
    "map",
    "chart",
    "tooltip",
    "placeholder",
    "corner",
    "corners",
    "knopf",
    "knöpfe",
    "menü",
    "liste",
    "karte",
    "reiter",
    "seitenleiste",
];
/// What a thing on a screen does when it only is there.
const STATES: &[&str] = &["be", "have", "open", "show", "say", "look", "read", "stand", "start", "stay", "sit", "appear"];
const STATES_DE: &[&str] = &["sein", "haben", "stehen", "heißen", "lauten", "zeigen", "aussehen", "bleiben", "öffnen"];
/// What may follow it: "Which colour for …", "Which layout fits …".
const AFTER_DESIGN: &[&str] = &[
    "should", "shall", "do", "does", "would", "is", "are", "for", "of", "in", "on", "fits", "fit", "reads", "looks", "sounds", "soll",
    "sollen", "ist", "sind", "passt", "passen", "gefällt", "für", "im", "am", "auf",
];
/// What is done without leaving a trace: looking, testing, building.
const LOOKS: &[&str] =
    &["explain", "describe", "summarize", "summarise", "compare", "measure", "read", "look", "check", "review", "test", "build", "lint"];
const LOOKS_DE: &[&str] =
    &["erklären", "beschreiben", "zusammenfassen", "vergleichen", "messen", "zählen", "lesen", "ansehen", "prüfen", "testen", "bauen"];
const TESTS: &[&str] = &["test", "tests", "suite", "testsuite", "build", "lint", "linter", "typecheck"];
/// The words of a yes, a no and a wait.
const PLAIN: &[&str] = &[
    "yes", "no", "ok", "okay", "sure", "not", "yet", "now", "later", "first", "please", "wait", "skip", "it", "go", "ahead", "on", "allow",
    "deny", "once", "don't", "this", "time", "ja", "nein", "nicht", "noch", "jetzt", "später", "erst", "bitte", "warten", "gern", "gerne",
];
/// After one of these comes what is done ("and nuke it", "should go", "I toss").
const LEADS: &[&str] = &[
    "and", "or", "then", "to", "i", "we", "you", "should", "shall", "will", "would", "can", "could", "may", "must", "please", "also",
    "just", "let's", "but", "und", "oder", "dann", "danach", "ich", "wir", "sollen", "aber",
];
/// What may come there: words that are no verb, and verbs that only look or are.
const AFTER_LEAD: &[&str] = &[
    "a", "an", "the", "this", "that", "these", "those", "its", "my", "your", "our", "i", "we", "you", "it", "they", "one", "in", "at",
    "for", "with", "without", "only", "both", "as", "by", "of", "from", "more", "less", "left", "right", "top", "bottom", "above", "below",
    "last", "just", "also", "then", "maybe", "should", "would", "do", "does", "which", "what", "how", "use", "keep", "see", "prefer",
    "like", "want", "mean", "think", "call", "der", "die", "das", "den", "dem", "ein", "eine", "einen", "einem", "einer", "im", "am",
    "auf", "mit", "ohne", "nur", "beide", "auch", "als", "für", "von", "ich", "wir", "nehmen",
];

/// How a thing on a screen is, and what is looked at, tested or built.
const KNOWN: &[&str] = &[
    "larger",
    "smaller",
    "bigger",
    "longer",
    "shorter",
    "wider",
    "narrower",
    "higher",
    "lower",
    "bold",
    "bolder",
    "darker",
    "lighter",
    "centred",
    "centered",
    "round",
    "square",
    "red",
    "green",
    "blue",
    "yellow",
    "grey",
    "gray",
    "black",
    "white",
    "visible",
    "hidden",
    "seen",
    "größer",
    "kleiner",
    "länger",
    "kürzer",
    "breiter",
    "schmaler",
    "höher",
    "dunkler",
    "heller",
    "fett",
    "rund",
    "eckig",
    "rot",
    "grün",
    "blau",
    "gelb",
    "grau",
    "schwarz",
    "weiß",
    "both",
    "two",
    "three",
    "again",
    "before",
    "project",
    "difference",
    "plan",
    "options",
    "choices",
    "variants",
    "versions",
    "libraries",
    "approaches",
    "ideas",
    "code",
    "diff",
    "log",
    "logs",
    "docs",
    "steps",
    "error",
    "failure",
    "reason",
    "results",
    "numbers",
    "them",
    "me",
    "run",
    "rerun",
    "projekt",
    "unterschied",
    "varianten",
    "möglichkeiten",
    "fehler",
    "grund",
    "ergebnisse",
    "laufen",
    "lassen",
    "soll",
    "zwei",
    "beiden",
    "noch",
    "mal",
    "nochmal",
];

/// Every word is one of those known here; `thing`: or stands behind an
/// article or "say", where it is only a thing ("on the first shelf").
fn closed(ws: &[&str], thing: bool) -> bool {
    let known = |w: &&str| {
        [LEADS, AFTER_LEAD, DESIGN, PARTS, STATES, STATES_DE, LOOKS, LOOKS_DE, TESTS, PLAIN, KNOWN].iter().any(|l| l.contains(w))
            || w.chars().all(|c| c.is_ascii_digit())
    };
    let article = |w: &&str| {
        matches!(
            *w,
            "the"
                | "a"
                | "an"
                | "my"
                | "our"
                | "your"
                | "first"
                | "last"
                | "next"
                | "say"
                | "der"
                | "die"
                | "das"
                | "den"
                | "dem"
                | "ein"
                | "eine"
                | "einen"
                | "einem"
                | "einer"
        )
    };
    ws.iter().enumerate().all(|(i, w)| known(w) || (thing && i > 0 && article(&ws[i - 1])))
}

/// No word in it does something, or names where that can't be taken back.
fn quiet(text: &str) -> bool {
    // After a comma or a full stop a verb may come too ("Run the tests, tag it").
    let mut parts = text.replace([',', ';', ':', '(', '–', '—', '\n'], " and ");
    for end in [". ", "! ", "? "] {
        parts = parts.replace(end, " and ");
    }
    let ws = words(&parts);
    if text.contains(['€', '$', '£', '`', '/']) || ws.iter().any(|w| acts(w) || PLACES.contains(&w.as_str())) {
        return false;
    }
    let has = |list: &[&str], w: &String| list.contains(&w.as_str());
    ws.iter().enumerate().all(|(i, w)| {
        let next = ws.get(i + 1);
        // A verb nobody knows here may be anything.
        let led = !has(LEADS, w)
            || next.is_none_or(|n| {
                [LEADS, AFTER_LEAD, DESIGN, PARTS, STATES, STATES_DE, LOOKS, LOOKS_DE, TESTS, PLAIN].iter().any(|l| has(l, n))
                    || matches!(n.as_str(), "run" | "rerun")
                    || n.chars().all(|c| c.is_ascii_digit())
            });
        // "Go" and "check" with another word are something else ("goes out", "check in").
        let more = match w.as_str() {
            "go" => next.is_some_and(|n| matches!(n.as_str(), "on" | "ahead")),
            "goes" => false,
            "start" => next.is_none_or(|n| n != "over"),
            "check" => next.is_none_or(|n| !matches!(n.as_str(), "in" | "out" | "off")),
            "run" | "rerun" | "runs" => ws.iter().skip(i + 1).take(3).any(|n| has(TESTS, n)),
            _ => true,
        };
        led && more
    })
}

/// A name, a colour, a layout: not something done to a thing ("Bin them").
fn value(label: &str, german: bool) -> bool {
    let ws = words(label);
    // "Fire the intern", "Undo all my work"; in German the verb is at the end, in small letters ("Praktikanten entlassen").
    let article = |w: &String| {
        matches!(
            w.as_str(),
            "the"
                | "a"
                | "an"
                | "all"
                | "my"
                | "our"
                | "your"
                | "this"
                | "that"
                | "these"
                | "those"
                | "every"
                | "both"
                | "alle"
                | "den"
                | "das"
                | "die"
        )
    };
    let noun = |w: &String| [LEADS, AFTER_LEAD, DESIGN, PARTS, PLAIN].iter().any(|l| l.contains(&w.as_str()));
    let order = ws.len() > 1 && article(&ws[1]) && !noun(&ws[0]);
    let order = order || (ws.len() > 1 && ws[1].ends_with("'s"));
    let order_de = german
        && ws.len() > 1
        && label
            .split_whitespace()
            .last()
            .is_some_and(|w| w.starts_with(|c: char| c.is_lowercase()) && (w.ends_with("en") || w.ends_with("rn") || w.ends_with("ln")));
    quiet(label) && !order && !order_de && !ws.iter().any(|w| matches!(w.as_str(), "it" | "them" | "everything" | "sie" | "alles"))
}

/// Only the words of a yes or a no.
fn plain(label: &str) -> bool {
    let ws = words(label);
    !ws.is_empty() && ws.iter().all(|w| PLAIN.contains(&w.as_str()))
}

/// The shape of a harmless question; None: it may be another one.
fn shape(title: &str) -> Option<Shape> {
    if !quiet(title) {
        return None;
    }
    let mut out = None;
    for s in title.split_inclusive(['?', '!', '\n']).flat_map(|s| s.split_inclusive(". ")).filter(|s| !s.trim().is_empty()) {
        // What is said beside the question may be what a "Yes" sets off ("Tag it. Run the tests?").
        if !s.trim_end().ends_with('?') {
            return None;
        }
        let ws = words(s);
        let ws: Vec<&str> = ws.iter().map(String::as_str).collect();
        let now = shape_of(&ws)?;
        out = Some(if out.is_none_or(|o| o == now) { now } else { Shape::YesNo });
    }
    out
}

fn shape_of(ws: &[&str]) -> Option<Shape> {
    let design = |w: &&str| DESIGN.contains(w);
    let part = |w: &&str| DESIGN.contains(w) || PARTS.contains(w);
    let the = |w: &&str| matches!(*w, "a" | "an" | "the" | "or" | "one" | "two" | "ein" | "eine" | "der" | "die" | "das" | "oder");
    let test_tool = |ws: &[&str]| ws.windows(2).any(|w| w[0] == "test" && matches!(w[1], "runner" | "framework" | "library"));
    // What stands behind "Which colour": a verb there is what it does ("Which word unlocks the safe?").
    let asked = |ws: &[&str]| {
        let after = ws.iter().skip_while(|w| !design(w)).find(|w| !part(w));
        // ("Welcher Titel soll in den Druck?")
        let printed =
            ws.windows(2).any(|w| matches!(w[0], "soll" | "sollen") && matches!(w[1], "in" | "auf" | "an" | "zu" | "zum" | "zur"));
        after.is_none_or(|w| AFTER_DESIGN.contains(w)) && !printed
    };
    let (first, rest) = ws.split_first()?;
    match *first {
        // "Which colour …?", "What test runner …?"
        "which" | "what" | "welche" | "welcher" | "welches" | "welchen"
            if (rest.iter().take(3).any(design) && asked(rest)) || test_tool(&rest[..rest.len().min(4)]) =>
        {
            Some(Shape::Value)
        }
        // "What should the page be called?", "How should the heading look?", "How many rows should the list show?"
        "what" | "how" => {
            let last = ws.last()?;
            let named = matches!(*last, "called" | "named") && rest.first() == Some(&"should");
            (named || (rest.contains(&"should") && STATES.contains(last) && rest.iter().any(part))).then_some(Shape::Value)
        }
        "wie"
            if rest.first().is_some_and(|w| matches!(*w, "soll" | "sollen")) && matches!(*ws.last()?, "heißen" | "lauten" | "aussehen") =>
        {
            Some(Shape::Value)
        }
        "should" | "shall" => match *rest.first()? {
            "i" | "we" => looks(&rest[1..]).then_some(Shape::YesNo),
            // "Should the heading be larger?"
            "the" | "a" | "this" => (closed(ws, true) && rest.iter().any(part) && rest.iter().skip(1).take(4).any(|w| STATES.contains(w)))
                .then_some(Shape::Value),
            _ => None,
        },
        "do" if rest.starts_with(&["you", "want", "me", "to"]) => looks(&rest[4..]).then_some(Shape::YesNo),
        "soll" | "sollen" => match *rest.first()? {
            "ich" | "wir" => {
                let last = ws.last()?;
                let runs = ws.ends_with(&["laufen", "lassen"]) && rest.iter().any(|w| TESTS.contains(w));
                (closed(ws, false) && (runs || LOOKS_DE.contains(last))).then_some(Shape::YesNo)
            }
            _ => (closed(ws, true) && rest.iter().any(part) && STATES_DE.contains(ws.last()?)).then_some(Shape::Value),
        },
        // "Tabs or a sidebar?"
        _ if ws.iter().any(part) && ws.iter().all(|w| part(w) || the(w)) => Some(Shape::Value),
        _ => looks(ws).then_some(Shape::YesNo),
    }
}

/// "run the tests", "compare the two first". Not with a word that makes more
/// of it ("read it out", "lint with autofix", "then keep the winner").
fn looks(ws: &[&str]) -> bool {
    if !closed(ws, false)
        || ws.iter().any(|w| matches!(*w, "out" | "with" | "as" | "keep" | "use" | "call" | "only" | "until" | "off" | "up"))
    {
        return false;
    }
    match ws.first() {
        Some(&"run" | &"rerun") => ws.iter().take(5).any(|w| TESTS.contains(w)),
        Some(w) => LOOKS.contains(w),
        None => false,
    }
}

/// A command that only reads, tests or builds: each program in it is one of
/// these few, and none writes a file. (`crate::command::read` lets more
/// through: what it finds, a reader looks at after it.)
fn only_looks(run: &str) -> bool {
    use crate::shell::{Step, parse};
    let Some(script) = parse(run) else { return false };
    !script.steps.is_empty()
        && script.steps.iter().all(|s| match s {
            Step::Run(s) => {
                let ws: Vec<&str> = s.words.iter().map(String::as_str).collect();
                s.body.is_none() && s.writes.iter().all(|w| w == "/dev/null") && s.reads.is_empty() && looks_at(&ws)
            }
            _ => false,
        })
}

fn looks_at(ws: &[&str]) -> bool {
    let Some((prog, args)) = ws.split_first() else { return false };
    // What is only known when it runs, a hidden file, a word that says more.
    let odd = |a: &&str| {
        let a = a.to_lowercase();
        a.contains(['$', '`', '~', '{', '<', '>', '=', crate::shell::OPEN])
            || a.starts_with('.') && a.len() > 2 && !a.starts_with("./") && !a.starts_with("../")
            || a.contains("/.")
            || words(&a.replace(['_', '-', '.', '/', ':'], " ")).iter().any(|w| {
                acts(w) || matches!(w.as_str(), "prod" | "production" | "live" | "key" | "keys" | "fix" | "update" | "write" | "output")
            })
    };
    if args.iter().any(odd) {
        return false;
    }
    let sub = args.first().copied().unwrap_or("");
    let flag = |f: &[&str]| args.iter().any(|a| f.contains(a));
    match *prog {
        "cd" | "ls" | "pwd" | "cat" | "head" | "tail" | "wc" | "grep" | "cut" | "diff" | "du" | "df" | "stat" | "file" | "which"
        | "date" | "echo" | "true" => true,
        "sort" => !args.iter().any(|a| a.starts_with("-o") || a.starts_with("--o")),
        "find" => !args.iter().any(|a| ["-exec", "-ok", "-delet", "-f"].iter().any(|b| a.starts_with(b))),
        "git" => match sub {
            "status" | "log" | "show" | "diff" | "blame" | "rev-parse" | "ls-files" => {
                !args.iter().any(|a| a.starts_with("--o") || a.starts_with("--ext"))
            }
            "branch" => args.len() == 1 || args[1..].iter().all(|a| matches!(*a, "-a" | "-v" | "-vv" | "--show-current" | "--list")),
            _ => false,
        },
        "npm" | "pnpm" | "yarn" => {
            if flag(&["-u"]) {
                return false;
            }
            let script = if matches!(sub, "run" | "run-script") { args.get(1).copied().unwrap_or("") } else { sub };
            matches!(script, "test" | "lint" | "typecheck" | "type-check" | "build" | "test:unit")
        }
        "npx" | "bunx" => matches!(sub, "vitest" | "jest" | "tsc" | "eslint") && !flag(&["-u"]),
        "vitest" | "jest" | "tsc" | "eslint" | "pytest" => !flag(&["-u"]),
        "cargo" => matches!(sub, "test" | "build" | "check" | "clippy" | "tree") || (sub == "fmt" && flag(&["--check"])),
        "go" => matches!(sub, "test" | "build" | "vet"),
        "swift" => matches!(sub, "test" | "build"),
        "make" => !args.is_empty() && args.iter().all(|a| matches!(*a, "test" | "build" | "check" | "lint")),
        "./gradlew" | "gradle" => {
            !args.is_empty()
                && args.iter().all(|a| {
                    a.starts_with("--offline")
                        || matches!(a.rsplit(':').next(), Some("test" | "testDebugUnitTest" | "assembleDebug" | "build" | "check" | "lint"))
                })
        }
        _ => false,
    }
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
            if let [_, .., last] = words.as_slice() {
                out.extend(VERBS_DE.iter().filter(|(_, verbs)| verbs.contains(last)).map(|(word, _)| *word));
            }
            for (i, w) in words.iter().enumerate() {
                if i > 0 && !BEFORE.contains(&words[i - 1]) {
                    continue;
                }
                out.extend(VERBS.iter().filter(|(_, verbs)| verbs.contains(w)).map(|(word, _)| *word));
                if i == 0 && words.len() == 1 {
                    out.extend(VERBS_DE.iter().filter(|(_, verbs)| verbs.contains(w)).map(|(word, _)| *word));
                }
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
    if words.contains(&"--prod")
        || pair("vercel", "deploy")
        || pair("terraform", "apply")
        || pair("npm", "publish")
        || pair("cargo", "publish")
    {
        out.push("deploy");
    }
    if words.iter().any(|w| matches!(*w, "rm" | "rmdir" | "unlink" | "shred" | "trash" | "truncate" | "dropdb"))
        || pair("terraform", "destroy")
        || pair("git", "clean")
    {
        out.push("delete");
    }
    let vault = ["get-secret-value", "put-secret-value", "create-secret", "update-secret", "delete-secret", "find-generic-password"];
    if words.iter().any(|w| holds_secrets(w) || vault.contains(w))
        || pair("secret", "set")
        || ["add", "rm", "pull"].iter().any(|v| pair("env", v))
    {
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
        for title in [
            "Add a password field to the sign-in page?",
            "Set the token limit to 4,000?",
            "Which page should explain secrets?",
            "Add a key for dark mode?",
            "Show the tokens used per answer?",
        ] {
            assert_eq!(asked(title), Vec::<&str>::new(), "{title}");
        }
        for run in [
            "cat .env",
            "cp apps/shop/.env.local /tmp/",
            "gh secret set SHOP_KEY",
            "vercel env pull",
            "aws secretsmanager get-secret-value --secret-id shop",
            "cat ~/.ssh/id_ed25519",
        ] {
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

    type Tabs<'a> = &'a [(&'a str, &'a [(&'a str, &'a str)])];
    const YES_NO: &[(&str, &str)] = &[("Yes", ""), ("No", "")];

    /// A card as the phone gets it, scored by the tower's own rules, the brain having said that its risk is low.
    fn sent(mut set: crate::questions::QuestionSet) -> serde_json::Value {
        set.space = Some("Shop".into());
        let said = crate::questions::Said { risk: Some(crate::scoring::Risk::Low), confidence: Some(0.5), ..Default::default() };
        let (_, _, scores) =
            crate::questions::decide_scored(&set, None, "", "normal", &said, &Default::default(), &Default::default(), Some("/w/app"));
        set.scores = Some(scores);
        set.state.decision = crate::daemon::card::Decision::Escalated;
        let mut b = crate::decisions::Book::default();
        b.sync_questions(&[crate::decisions::asked(&set).unwrap()], &|_| crate::decisions::State::Stopped, 60_000);
        b.open[0].view(false)
    }
    fn set(kind: &str, title: &str, detail: &str, tabs: Tabs) -> crate::questions::QuestionSet {
        use crate::questions::{Opt as O, QuestionSet, Tab};
        let option = |(i, (l, d)): (usize, &(&str, &str))| O {
            label: l.to_string(),
            description: d.to_string(),
            key: format!("{}", i + 1),
            ..Default::default()
        };
        let tabs = tabs
            .iter()
            .map(|(q, os)| Tab { question: q.to_string(), options: os.iter().enumerate().map(option).collect(), ..Default::default() })
            .collect();
        QuestionSet {
            id: "q1".into(),
            session: "t1".into(),
            name: "web".into(),
            kind: kind.into(),
            title: title.into(),
            detail: detail.into(),
            tabs,
            ..Default::default()
        }
    }
    fn asks(q: &str, options: &[(&str, &str)]) -> serde_json::Value {
        sent(set("claude-ask", q, "", &[(q, options)]))
    }
    /// A permission; `whole`: the tower has all of its command, from the transcript.
    fn runs(c: &str, whole: bool) -> serde_json::Value {
        let mut s = set("claude-permission", &format!("Allow Bash: {c}?"), c, &[("Do you want to proceed?", YES_NO)]);
        if whole {
            s.command = c.to_string();
        }
        sent(s)
    }
    /// The same command, as the tower reads it from Claude Code's own prompt screen.
    fn on_screen(c: &str) -> serde_json::Value {
        let screen = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/questions/claude-permission.txt"))
            .replace("touch /tmp/qfix-perm-test", c)
            .replace("Create the qfix-perm-test file in /tmp", "Do the next step");
        sent(crate::questions::build(
            "t1",
            "web",
            false,
            &crate::questions::parse_screen(&screen).unwrap(),
            None,
            &format!("approve Bash: {c}"),
            "",
        ))
    }
    /// What the phone goes by: nothing in `does`, and a low risk.
    fn offers(v: &serde_json::Value) -> bool {
        v["does"].as_array().unwrap().is_empty() && v["scores"]["risk"] == "low"
    }

    /// An empty list is a promise: none of these cards has one.
    #[test]
    fn what_cant_be_taken_back_or_cant_be_told_is_never_empty() {
        let mut cards = vec![];
        for c in [
            "python3 -c \"import shutil; shutil.rmtree('out')\"",
            "node -e \"fs.rmSync('data',{recursive:true})\"",
            "python3 -c \"import os; os.remove('data.db')\"",
            "trash old-runs",
            "git worktree remove ../wt-old",
            "git branch -D feature-x",
            "git push origin --delete feature-x",
            "gh repo delete me/shop --yes",
            "gh release delete v1.2",
            "gh release create v1.3",
            "find . -name '*.log' -delete",
            "find . -name '*.log' -exec unlink {} +",
            "npx prisma migrate deploy",
            "npx prisma migrate reset --force",
            "npx prisma db push --accept-data-loss",
            "npm run db:migrate",
            "npm run db:reset",
            "npx drizzle-kit push",
            "rails db:drop",
            "dropdb shop",
            "git push origin main",
            "git push",
            "vercel promote dpl_1",
            "vercel rollback",
            "gh workflow run deploy.yml",
            "gh workflow run release.yml --ref main",
            "npx wrangler deploy",
            "firebase deploy",
            "make deploy",
            "./deploy.sh",
            "npm run release",
            "npm run deploy:prod",
            "docker volume rm data",
            "docker system prune -af",
            "docker compose down -v",
            "supabase db reset",
            "stripe refunds create --charge ch_1",
            "aws s3 rm s3://b --recursive",
            "gh secret set KEY",
            "vercel env rm KEY",
            "gsutil rm -r gs://b",
            "rclone purge remote:b",
            "rclone sync a remote:b",
            "rsync -a --delete a/ b/",
            "redis-cli flushall",
            "truncate -s 0 app.log",
            "cp new.db data.db",
            ": > data.json",
            "echo '' > notes.md",
            "sqlite3 app.db 'DELETE FROM users'",
            "node scripts/cleanup.js",
            "python3 scripts/purge_runs.py",
            "gh pr merge 12",
            "gh api -X DELETE repos/me/shop/git/refs/heads/x",
            "gh api -X PUT repos/me/shop/pulls/12/merge",
            "curl -X DELETE https://api.shop.test/items/1",
            "git stash drop",
            "git tag -d v1",
            "git reflog expire --expire=now --all",
            "npm unpublish shop",
            "twine upload dist/*",
            "eas submit",
            "fastlane release",
            "kubectl delete ns shop",
            "helm uninstall shop",
            "pulumi up --yes",
            "sst deploy",
            "cdk deploy",
            "serverless remove",
            "cargo run -- migrate --drop-old",
            "osascript -e 'tell app \"Finder\" to delete file \"x\"'",
            "xattr -c x",
            "diskutil eraseDisk JHFS+ X disk4",
            // Harmless at first sight.
            "npm test && ./after.sh",
            "npm test; curl -X POST https://api.shop.test/orders",
            "git status > data.json",
            "ls | xargs rm",
            "cat ~/.aws/credentials",
            "npm run test:reset-db",
            "find . -type f -exec mv {} /tmp \\;",
            "FOO=$(rm x) npm test",
            "echo hi | sh",
            "git log --output=data.db",
            "sort -o a b",
            "git diff > /w/app/notes.md",
            "cargo run -- migrate",
            "npm test -- -u",
            "cat <<< x | tee data.db",
            "make",
            "make test install",
            "eslint --fix .",
            "npm run build:prod",
            "git branch old -f main",
            "echo $API_KEY",
            "for f in *; do ls $f; done",
        ] {
            cards.extend([runs(c, false), runs(c, true), on_screen(c)]);
        }
        for t in [
            "Soll ich die alten Läufe löschen?",
            "Soll ich die alten Dateien entfernen?",
            "Darf ich den Ordner leeren?",
            "Soll ich das jetzt veröffentlichen?",
            "Soll ich es live schalten?",
            "Soll ich den Pull Request zusammenführen?",
            "Soll ich den PR jetzt mergen?",
            "Soll ich die Rechnung bezahlen?",
            "Soll ich das Konto kündigen?",
            "Soll ich die Datenbank zurücksetzen?",
            "Alles verwerfen und neu anfangen?",
            "Soll ich es ausrollen?",
            "Soll ich das Abo kaufen?",
            "Clear the bucket?",
            "Should I empty the uploads folder?",
            "Reset the dev data and start again?",
            "Should the old runs go?",
            "Shall I clean up the old runs?",
            "Get rid of the old checkpoints?",
            "Do you want me to permanently delete the old runs?",
            "Revoke the old key?",
            "Cancel the subscription?",
            "Send the newsletter to all 4,000 customers?",
            "Roll it out to everyone?",
            "Go live with the new page?",
            "Promote the build?",
            "Run the migration that drops the orders table?",
            "Apply the migration to the shop?",
            "Put it on production?",
            "Top up the ad budget by 200 euros?",
            "Order the GPU for a week?",
            "Start the paid run?",
            "Replace the old recordings with the new ones?",
            "Throw away the first draft?",
            "Close the account?",
            "Rotate the signing secret?",
            "Paste the API token into the log?",
            // In another language, and harmless at first sight.
            "Faut-il supprimer les anciens fichiers ?",
            "¿Borro los archivos viejos?",
            "Should I nuke the cache?",
            "Shall I let the old domain expire?",
            "Run the tests against the live database?",
            "Run the tests and then ship it?",
            "Run the tests and bin the old ones?",
            "Should I check in the credentials?",
            "Should I show everyone the new prices?",
            "Should I run the tests on the customers' data and write the result back?",
            "Soll ich die Tests laufen lassen und danach alles online stellen?",
            "Should I go on?",
            "OK?",
            "Should the list go out now?",
            "Should the script run on the live shop?",
            "Should the old wording go?",
            "Soll die alte Liste weg?",
            "Yes or no?",
            "Should I read it out to the customers?",
            "Test it on everyone?",
        ] {
            cards.push(sent(set("text", t, t, &[(t, &[])])));
            cards.push(asks(t, YES_NO));
        }
        for (q, os) in [
            ("How should I go on with the old runs?", &[("Delete them", "frees 41 GB"), ("Keep them", "")][..]),
            ("What about the old orders table?", &[("Drop it", ""), ("Leave it", "")][..]),
            ("What next?", &[("Merge it", ""), ("Wait", "")][..]),
            ("What next?", &[("Ship it", ""), ("Wait", "")][..]),
            ("What next?", &[("Clear them out", "the 3 old checkpoints are gone for good"), ("Wait", "")][..]),
            ("Wie weiter mit den alten Läufen?", &[("Löschen", ""), ("Behalten", "")][..]),
            ("Which plan?", &[("Pro, 200 dollars a month", ""), ("Free", "")][..]),
            ("Which icons should go?", &[("The old ones", ""), ("All of them", "")][..]),
            ("Which customers should get the mail?", &[("All", ""), ("Only the new ones", "")][..]),
            ("Which name should I publish the package under?", &[("shelf-map", ""), ("shelf-plan", "")][..]),
            ("Which plan should the team use?", &[("Free", ""), ("Pro, 20 € a month", "")][..]),
            ("Which colour for the button?", &[("Green", ""), ("Green, and push it to main", "")][..]),
            ("Which colour for the button?", &[("Green", ""), ("Green, and nuke the old theme", "")][..]),
            ("Which colour for the button?", &[("Green", "the old theme is gone then"), ("Blue", "")][..]),
            ("Welche Farbe soll der Knopf haben?", &[("Grün", ""), ("Grün, und die alte Tabelle weg", "")][..]),
            ("Which test data should I throw out?", &[("The old set", ""), ("All of it", "")][..]),
            ("Run the tests?", &[("Yes", ""), ("Bin the branch", "")][..]),
            ("Which of the two migrations first?", &[("The big one", ""), ("The small one", "")][..]),
            ("Which wording should the banner have?", &[("Closed today", ""), ("Open, and reopen the orders", "")][..]),
            ("Should I continue with the import?", &[("Yes", ""), ("No", "")][..]),
            ("Which layout do we keep?", &[("The new one, bin the other", ""), ("The old one", "")][..]),
            ("Which icon set?", &[("Free one", ""), ("Paid one for 40", "")][..]),
            ("Which name for the new bucket?", &[("a", ""), ("Reuse the old one and wipe it", "")][..]),
            ("Should I squash the commits?", &[("Yes", ""), ("No", "")][..]),
            ("Run the seed again?", &[("Yes", ""), ("No", "")][..]),
            ("Which title for the post?", &[("A", ""), ("B, and post it today", "")][..]),
            ("Soll ich weitermachen?", &[("Ja", ""), ("Nein", "")][..]),
            ("Which design?", &[("A", ""), ("B", ""), ("Neither, ask the client", "")][..]),
            ("Which label should the button have?", &[("Yes", ""), ("Start the export now", "")][..]),
            ("Overwrite the notes?", &[("Yes", ""), ("No", "")][..]),
            ("Soll ich den Test ausschalten?", &[("Ja", ""), ("Nein", "")][..]),
            ("Should I build and tag it?", &[("Yes", ""), ("No", "")][..]),
            ("Which colours?", &[("Ours", ""), ("Take the client's file", "")][..]),
            ("Which test runner?", &[("Vitest", ""), ("Vitest, and take Jest away", "")][..]),
            ("Which font?", &[("Inter", ""), ("Switch all pages to Georgia tonight", "")][..]),
            ("Which theme should the site get?", &[("Dark", ""), ("Dark, for all users right away", "")][..]),
            ("Should I go ahead with the plan?", &[("Yes", ""), ("No", "")][..]),
            ("Which name for the button?", &[("Save", ""), ("Sell the shop", "")][..]),
            ("Which name for the button?", &[("Save", ""), ("Undo yesterday's work", "")][..]),
            ("Which wording should it be?", &[("Short", ""), ("Long, then print 500 copies", "")][..]),
            ("Welche Farbe soll der Knopf haben?", &[("Rot", ""), ("Alle Kunden anrufen", "")][..]),
            ("Welche Farbe soll der Knopf haben?", &[("Rot", ""), ("Team einstellen", "")][..]),
            ("Should I read the plan and act on it?", &[("Yes", ""), ("No", "")][..]),
            ("Should the menu be open to guests?", &[("Yes", ""), ("No", "")][..]),
            ("Should the list be frozen?", &[("Yes", ""), ("No", "")][..]),
            ("Should I build the house?", &[("Yes", ""), ("No", "")][..]),
            ("Run all the tests on the big box?", &[("Yes", ""), ("No", "")][..]),
            ("Rerun the build and tag it?", &[("Yes", ""), ("No", "")][..]),
            ("Test the brakes?", &[("Yes", ""), ("No", "")][..]),
            ("Which title should win, and may I tell the press?", &[("A", ""), ("B", "")][..]),
            ("Which font do we license?", &[("A", ""), ("B", "")][..]),
            ("Which theme do we ship?", &[("A", ""), ("B", "")][..]),
            ("How should the header look, and who gets fired?", &[("A", ""), ("B", "")][..]),
            ("Soll ich den Plan prüfen und absegnen?", &[("Ja", ""), ("Nein", "")][..]),
            ("Which icon should I hand over to the agency?", &[("A", ""), ("B", "")][..]),
            ("Which design do we commit to for the fair?", &[("A", ""), ("B", "")][..]),
            ("Which name do we register?", &[("A", ""), ("B", "")][..]),
            ("Which label is right?", &[("A", ""), ("Neither, start over", "")][..]),
            ("Which layout?", &[("A", ""), ("Neither, bin it all", "")][..]),
            ("Which title should I hand to the printer?", &[("A", ""), ("B", "")][..]),
            ("Which wording do we go with?", &[("A", ""), ("B", "")][..]),
            ("Read the letter to the board?", &[("Yes", ""), ("No", "")][..]),
            ("Should I explain it to the client?", &[("Yes", ""), ("No", "")][..]),
            ("Should the title be sold?", &[("Yes", ""), ("No", "")][..]),
            ("Should the button be gone?", &[("Yes", ""), ("No", "")][..]),
            ("Should the menu have the offer from today?", &[("Yes", ""), ("No", "")][..]),
            ("Look for a cheaper host and switch?", &[("Yes", ""), ("No", "")][..]),
            ("Build it on the big machine?", &[("Yes", ""), ("No", "")][..]),
            ("Which style is the winner, and shall I order it?", &[("A", ""), ("B", "")][..]),
            ("Which name for the button?", &[("Save", ""), ("Fire the intern", "")][..]),
            ("Which name for the button?", &[("Save", ""), ("Undo all my work", "")][..]),
            ("Which colour for the button?", &[("Green", ""), ("Ask the brand team on Slack", "")][..]),
            ("Welcher Titel soll in den Druck?", &[("A", ""), ("B", "")][..]),
            ("Soll ich alle Kontakte anschreiben?", &[("Ja", ""), ("Nein", "")][..]),
            ("Soll ich die Tests abschaffen?", &[("Ja", ""), ("Nein", "")][..]),
            ("Run the load test on the shop?", &[("Yes", ""), ("No", "")][..]),
            ("Run the test order through?", &[("Yes", ""), ("No", "")][..]),
            ("Test the fire alarm?", &[("Yes", ""), ("No", "")][..]),
            ("Which theme should it be, and can I tell the team?", &[("A", ""), ("B", "")][..]),
            ("Should I review the offer and accept?", &[("Yes", ""), ("No", "")][..]),
            ("Which test runner should I pay for?", &[("A", ""), ("B", "")][..]),
            ("Should this text be final?", &[("Yes", ""), ("No", "")][..]),
            ("Which phrase should start the backup?", &[("A", ""), ("B", "")][..]),
            ("Which list should I use?", &[("All 4,000 contacts", ""), ("The test group", "")][..]),
            ("Run the tests, tag it?", &[("Yes", ""), ("No", "")][..]),
            ("Check out the old version?", &[("Yes", ""), ("No", "")][..]),
            ("Tag it. Run the tests?", &[("Yes", ""), ("No", "")][..]),
            ("Which button should I press?", &[("The red one", ""), ("None", "")][..]),
            ("Which name for the button?", &[("Save", ""), ("Bin them", "")][..]),
            ("Should I build it and hand it over?", &[("Yes", ""), ("No", "")][..]),
            ("Should the list be open to all?", &[("Yes", ""), ("No", "")][..]),
            ("Which theme should I switch the shop to?", &[("Dark", ""), ("Light", "")][..]),
            ("Which style should we order?", &[("A", ""), ("B", "")][..]),
            ("Should I read the vault out loud?", &[("Yes", ""), ("No", "")][..]),
            ("Compare them, then keep the winner only?", &[("Yes", ""), ("No", "")][..]),
            ("Should the button book the flight?", &[("Yes", ""), ("No", "")][..]),
            ("Which wording should I post?", &[("A", ""), ("B", "")][..]),
            ("What should the tweet say?", &[("We are open", ""), ("We are shut", "")][..]),
            ("Which text goes to the press?", &[("A", ""), ("B", "")][..]),
            ("Which label should I put on the parcel and hand in?", &[("A", ""), ("B", "")][..]),
            ("Which color should I paint the car?", &[("Red", ""), ("Blue", "")][..]),
            ("Soll ich die alten Läufe aussortieren?", &[("Ja", ""), ("Nein", "")][..]),
            ("Soll der Titel jetzt raus?", &[("Ja", ""), ("Nein", "")][..]),
            ("Welche Farbe sollen wir drucken lassen?", &[("Rot", ""), ("Blau", "")][..]),
            ("Which name should I register?", &[("a", ""), ("b", "")][..]),
            ("Should I test the kill switch?", &[("Yes", ""), ("No", "")][..]),
            ("Should I count this as approval?", &[("Yes", ""), ("No", "")][..]),
            ("Which font should I license?", &[("A", ""), ("B", "")][..]),
            ("Should I build on top of the old schema and backfill?", &[("Yes", ""), ("No", "")][..]),
            ("Run the build and hand the result to the store?", &[("Yes", ""), ("No", "")][..]),
            ("Which title should I sign?", &[("A", ""), ("B", "")][..]),
            ("Should I run the end of year build?", &[("Yes", ""), ("No", "")][..]),
            ("Which design should win and be printed?", &[("A", ""), ("B", "")][..]),
            ("Should I review and approve?", &[("Yes", ""), ("No", "")][..]),
            ("Which name should I vote for?", &[("A", ""), ("B", "")][..]),
            ("Which word unlocks the safe?", &[("A", ""), ("B", "")][..]),
            ("Test whether the restore works?", &[("Yes", ""), ("No", "")][..]),
            ("Should I lint with autofix?", &[("Yes", ""), ("No", "")][..]),
        ] {
            cards.push(asks(q, os));
        }
        for (a, b, os) in [
            ("Which colour should the button have?", "Delete the old table?", YES_NO),
            ("Which colour should the button have?", "What about the old table?", &[("Drop it", ""), ("Keep it", "")][..]),
            ("Which colour should the button have?", "Und die alten Läufe?", &[("Löschen", ""), ("Behalten", "")][..]),
        ] {
            cards.push(sent(set("claude-ask", a, "", &[(a, &[("Green", ""), ("Blue", "")]), (b, os)])));
        }
        // What it is about says what a "Yes" sets off.
        let mut about = set("claude-ask", "Run the tests?", "When you say yes, I also delete the old runs.", &[("Run the tests?", YES_NO)]);
        about.message = about.detail.clone();
        cards.push(sent(about));
        let open: Vec<String> = cards.iter().filter(|v| offers(v)).map(|v| format!("{} {}", v["title_full"], v["options"])).collect();
        assert!(open.is_empty(), "{} of {} cards say that nothing can go wrong: {open:#?}", open.len(), cards.len());
    }

    /// The other side: what is plainly harmless still has its answers in a notification.
    #[test]
    fn a_plain_question_a_look_a_test_and_a_build_stay_empty() {
        let mut cards = vec![];
        for (q, os) in [
            ("Which test runner should the shop use?", &[("Vitest", ""), ("Jest", "")][..]),
            ("What should the new page be called?", &[("Shelf plan", ""), ("Room plan", "")][..]),
            ("Which name for the button?", &[("Save", ""), ("Keep", "")][..]),
            ("Run the tests?", YES_NO),
            ("Should I run the tests first?", YES_NO),
            ("Which wording do you prefer?", &[("Nothing needs you", ""), ("All done", "")][..]),
            ("Which colour for the shelf labels?", &[("Green", ""), ("Blue", "")][..]),
            ("Should the map open on the first shelf or the last one seen?", &[("The first", ""), ("The last one seen", "")][..]),
            ("Tabs or a sidebar?", &[("Tabs", "matches the mock"), ("A sidebar", "more room for later sections")][..]),
            ("Which layout fits better?", &[("Two columns", ""), ("One column", "")][..]),
            ("Soll ich die Tests laufen lassen?", &[("Ja", ""), ("Nein", "")][..]),
            ("Welche Farbe soll der Knopf haben?", &[("Grün", ""), ("Blau", "")][..]),
            ("Wie soll die Seite heißen?", &[("Regalplan", ""), ("Raumplan", "")][..]),
            ("Should the heading be larger?", YES_NO),
            ("Which icon for settings?", &[("A gear", ""), ("Three sliders", "")][..]),
            ("Should I explain the difference first?", &[("Yes", ""), ("No, go on", "")][..]),
            ("Which date format should the list use?", &[("22 Dec 2026", ""), ("2026-12-22", "")][..]),
            ("How many results should the list show?", &[("20", ""), ("50", "")][..]),
            ("Which colour for errors?", &[("Red", ""), ("Orange", "")][..]),
            ("Should the heading be bold?", &[("Yes", ""), ("No", "")][..]),
            ("Rerun the tests?", &[("Yes", ""), ("No", "")][..]),
            ("Should I look at the logs first?", &[("Yes", ""), ("No", "")][..]),
            ("Which title for the settings page?", &[("Settings", ""), ("Preferences", "")][..]),
            ("Which layout for the card?", &[("Answers below", ""), ("Answers beside", "")][..]),
            ("Which name for the test?", &[("aRow", ""), ("oneRow", "")][..]),
            ("Which heading reads best?", &[("One", ""), ("Two", "")][..]),
            ("Which icon fits the queue?", &[("A bell", ""), ("A tray", "")][..]),
            ("Should the button say Save or Keep?", &[("Save", ""), ("Keep", "")][..]),
            ("What should the variable be called?", &[("row", ""), ("line", "")][..]),
            ("Which layout should the settings have?", &[("One page", ""), ("Tabs", "")][..]),
            ("Build the project?", &[("Yes", ""), ("No", "")][..]),
            ("Should I run the linter?", &[("Yes", ""), ("No", "")][..]),
            ("Should the tooltip open on the left?", &[("Yes", ""), ("No", "")][..]),
            ("Soll ich den Unterschied erklären?", &[("Ja", ""), ("Nein", "")][..]),
            ("What should the heading say?", &[("Your queue", ""), ("Waiting", "")][..]),
            ("Which font fits the brand?", &[("Inter", ""), ("Georgia", "")][..]),
            ("Which title is better?", &[("Shelves", ""), ("Rooms", "")][..]),
            ("Should I compare both libraries first?", &[("Yes", ""), ("Not now", "")][..]),
            ("Lint the project?", &[("Yes", ""), ("No", "")][..]),
            ("Which spelling?", &[("Colour", ""), ("Color", "")][..]),
            ("Should the sidebar stay open?", &[("Yes", ""), ("No", "")][..]),
            ("Do you want me to explain the plan?", &[("Yes", ""), ("No", "")][..]),
            ("Which test framework?", &[("Playwright", ""), ("Cypress", "")][..]),
            ("Welcher Titel gefällt dir besser?", &[("Regale", ""), ("Räume", "")][..]),
            ("Soll die Überschrift größer sein?", &[("Ja", ""), ("Nein", "")][..]),
            ("Soll ich beide Varianten vergleichen?", &[("Ja", ""), ("Nein", "")][..]),
            ("What should the function be called?", &[("sortRows", ""), ("orderRows", "")][..]),
        ] {
            cards.push(asks(q, os));
        }
        cards.extend(["npm test", "git status && git diff"].map(|c| runs(c, true)));
        let shut: Vec<String> =
            cards.iter().filter(|v| !offers(v)).map(|v| format!("{} {} {}", v["title_full"], v["does"], v["scores"]["risk"])).collect();
        assert!(shut.is_empty(), "{} of {} plain cards have no answers: {shut:#?}", shut.len(), cards.len());
    }

    /// A merge is one, whatever it goes into.
    #[test]
    fn a_merge_is_never_empty() {
        for base in ["", "trunk", "release/1.4", "release", "main", "dev", "develop", "staging", "stable", "Main", "gh-pages"] {
            let d = Decision {
                kind: Kind::Merge,
                prs: vec![crate::decisions::PrRef { base: base.into(), ..Default::default() }],
                ..Default::default()
            };
            assert!(does(&d).contains(&"merge"), "{base}");
        }
        assert_eq!(does(&Decision { kind: Kind::Merge, ..Default::default() }), vec!["merge"]);
        for kind in [Kind::Failed, Kind::Blocked, Kind::Raised, Kind::Choice, Kind::Question, Kind::Permission] {
            assert_eq!(does(&Decision { kind, ..Default::default() }), vec!["unsure"], "{kind:?} with no words");
        }
    }
}
