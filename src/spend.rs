//! Whether a yes to a question spends money: buying, booking, ordering,
//! upgrading a plan, subscribing, renewing, paying, or an answer with a price
//! (English and German). Always the user's (`questions::must_escalate`), and
//! no yes of the tower's own (a PR, a dev deploy, a standing answer) covers it.
//!
//! Read clause by clause, from what is asked and what its options say: never
//! from the session's task, nor a shell command. A shop's own words ("the buy
//! button", "sort order", "the booking page") and what something has cost
//! already ("the run cost 2 dollars, shall I commit?") spend nothing. In doubt
//! it does: a card too many costs a look.

use crate::questions::QuestionSet;

/// A yes to `set` spends money, by its question, its options, the replies
/// recommended for it, and the message's own words around the question.
pub fn asked(set: &QuestionSet) -> bool {
    let mut parts: Vec<String> = vec![set.title.clone()];
    for t in &set.tabs {
        parts.push(t.question.clone());
        parts.extend(t.options.iter().flat_map(|o| [o.label.clone(), o.description.clone()]));
    }
    match set.kind.as_str() {
        "text" => {
            for o in set.recommendations.iter().flatten().flat_map(|r| r.options.iter()) {
                parts.push(o.label.clone());
                parts.extend(o.choice.as_str().or_else(|| o.choice["other"].as_str()).map(String::from));
            }
            parts.extend(crate::questions::asked_parts(&set.detail));
        }
        "claude-ask" => {}
        // A plan is read as a plan, and a command by what it does (`questions::reason_of`).
        "claude-plan" => return false,
        _ if crate::questions::shell_command(set).is_some() => return false,
        _ => {}
    }
    parts.iter().any(|p| spends(p))
}

/// Doing what `text` says, or saying yes to it, spends money.
pub fn spends(text: &str) -> bool {
    clauses(text).iter().any(|c| {
        let ws: Vec<&str> = c.iter().map(String::as_str).collect();
        let works = works(&ws);
        buys(&ws) || plan(&ws) || (price(&ws, works) && !reported(&ws))
    })
}

/// The clauses of `text`, each as its bare words in lower case: what a comma,
/// a colon or an "and" joins is two of them, a decimal comma is none.
fn clauses(text: &str) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![vec![]];
    for line in text.lines() {
        for raw in line.split_whitespace() {
            let bare = raw.to_lowercase();
            let w = bare.trim_matches(|c: char| !(c.is_alphanumeric() || "€$£".contains(c))).replace(['’', '\''], "");
            if matches!(w.as_str(), "and" | "but" | "or" | "und" | "aber" | "oder" | "so" | "then") {
                out.push(vec![w]);
                continue;
            }
            if w.is_empty() {
                // ("–", "->": what stands after it is said apart.)
                out.push(vec![]);
                continue;
            }
            // A path, a link or a name in code says nothing of money.
            if !(bare.contains("://") || w.matches('/').count() > 1 || w.contains('_') || w.contains("::")) {
                out.last_mut().unwrap().push(w);
            }
            if raw.ends_with([',', ';', ':', '.', '!', '?', ')']) {
                out.push(vec![]);
            }
        }
        out.push(vec![]);
    }
    out.retain(|c| !c.is_empty());
    out
}

/// What a shop's software is made of: "the buy button", "the order form".
const PARTS: &[&str] = &[
    "button", "buttons", "page", "pages", "form", "forms", "flow", "flows", "link", "links", "endpoint", "endpoints", "api", "table", "tables", "status", "number", "numbers", "list", "lists", "screen",
    "screens", "route", "routes", "test", "tests", "field", "fields", "column", "columns", "history", "view", "views", "component", "event", "events", "handler", "handlers", "service", "confirmation",
    "process", "step", "steps", "label", "labels", "text", "texts", "dialog", "module", "model", "record", "records", "data", "id", "ids", "email", "emails", "mail", "mails", "widget", "calendar",
    "by", "of", "matters", "logic", "code", "function", "queue", "hook", "webhook", "stream", "streams", "schema", "type", "types", "states", "state", "icon", "tab", "menu", "overview", "summary",
    "mode", "price", "prices", "count", "total", "totals", "system", "app", "schnittstelle", "seite", "formular", "knopf", "maske",
];

/// The one word that says a yes buys something, used as what is done.
fn buys(ws: &[&str]) -> bool {
    let next = |i: usize| ws.get(i + 1).copied().unwrap_or("");
    let before = |i: usize| i.checked_sub(1).map_or("", |k| ws[k]);
    // (At the start of an option, or after "I", "to", "we", "or …": something done, not "the order".)
    let done = |i: usize| {
        !PARTS.contains(&next(i))
            && matches!(before(i), "" | "i" | "we" | "to" | "and" | "or" | "so" | "then" | "just" | "now" | "also" | "please" | "me" | "must" | "should" | "not" | "first" | "you" | "already" | "simply" | "directly")
    };
    let sorted = ws.iter().any(|w| ["sort", "sorted", "sorting", "alphabetically", "ascending", "descending"].contains(w)) || ws.windows(2).any(|p| p[0] == "by" && ["name", "date", "price", "size", "number", "time", "id"].contains(&p[1]));
    ws.iter().enumerate().any(|(i, w)| match *w {
        "buy" | "purchase" | "pay" | "book" | "prepay" | "repurchase" | "reorder" => done(i) && !(*w == "pay" && next(i) == "attention"),
        "order" => done(i) && !sorted,
        "buying" | "purchasing" | "paying" | "booking" | "ordering" => {
            matches!(next(i), "a" | "an" | "the" | "it" | "them" | "more" | "another" | "one" | "two" | "three" | "extra" | "additional" | "for" | "new") || next(i).starts_with(|c: char| c.is_ascii_digit())
        }
        "kaufen" | "kaufe" | "nachkaufen" | "zukaufen" | "bestellen" | "bestelle" | "nachbestellen" | "buchen" | "buche" | "dazubuchen" | "abonnieren" | "abonniere" | "bezahlen" | "bezahle" => {
            // ("Können Gäste hier Boote buchen?": what the shop's guests do.)
            !ws.iter().any(|w| matches!(*w, "kunden" | "gäste" | "nutzer" | "besucher" | "kunde" | "gast"))
        }
        "subscribe" | "subscribing" => {
            !ws[i..].iter().any(|w| {
                matches!(*w, "event" | "events" | "stream" | "streams" | "store" | "channel" | "channels" | "topic" | "topics" | "change" | "changes" | "state" | "update" | "updates" | "webhook" | "socket" | "queue" | "signal" | "feed" | "button" | "page" | "form" | "component" | "hook" | "link" | "users")
            })
        }
        _ => false,
    })
}

/// A plan, a tier, seats or credits that cost more: taking, upgrading or renewing one.
fn plan(ws: &[&str]) -> bool {
    let has = |of: &[&str]| ws.iter().any(|w| of.contains(w));
    let thing = has(&[
        "plan", "tier", "subscription", "account", "seat", "seats", "licence", "licences", "license", "licenses", "credits", "tarif", "abo", "abonnement", "lizenz", "lizenzen", "konto", "guthaben", "vertrag", "domain", "contract",
    ]);
    // ("The bigger plan": a plan of work isn't sold in sizes.)
    let sold = ws.windows(2).any(|p| {
        matches!(p[0], "paid" | "pro" | "premium" | "team" | "business" | "enterprise" | "bigger" | "larger" | "higher" | "starter" | "größere" | "größeren" | "höhere" | "höheren" | "kostenpflichtige" | "kostenpflichtigen" | "bezahlten" | "bezahlte")
            && matches!(p[1], "plan" | "tier" | "account" | "subscription" | "tarif" | "abo" | "version" | "lizenz" | "konto")
    });
    let more = has(&["upgrade", "upgrading", "renew", "renewing", "top", "extend", "extra", "additional", "upgraden", "hochstufen", "verlängern", "verlängere", "abschließen", "abschliessen", "aufladen", "aufstocken"]);
    sold || (thing && more && !has(PARTS)) || has(&["kostenpflichtig", "kostenpflichtige", "kostenpflichtigen", "bezahlplan"])
}

const CURRENCY: &[&str] = &["€", "£", "euro", "euros", "eur", "dollar", "dollars", "usd", "gbp", "chf", "franken", "cent", "cents", "bucks"];

/// A price in `ws`. `works`: the clause is about showing or writing one, so only what is paid again and again counts.
fn price(ws: &[&str], works: bool) -> bool {
    ws.iter().enumerate().any(|(i, w)| {
        let next = ws.get(i + 1).copied().unwrap_or("");
        let after = ws.get(i + 2).copied().unwrap_or("");
        let before = i.checked_sub(1).map_or("", |k| ws[k]);
        let glued = w.split_once('/').filter(|(a, _)| amount(a.trim_matches(['€', '$', '£'])));
        let each = |x: &str| matches!(x, "month" | "mo" | "year" | "yr" | "week" | "seat" | "user" | "monat" | "jahr" | "nutzer" | "monthly" | "yearly" | "annually" | "monatlich" | "jährlich" | "head");
        let often = |a: &str, b: &str| each(a) || (matches!(a, "a" | "an" | "per" | "pro" | "im" | "je" | "each" | "every") && each(b));
        if amount(w) && often(next, after) || glued.is_some_and(|(_, b)| each(b)) {
            return true;
        }
        let bare = w.trim_matches(['€', '$', '£']);
        let signed = bare.len() < w.len() && amount(bare);
        // ("$1" is a script's first argument.)
        let argument = w.starts_with('$') && bare.len() == 1 && !matches!(before, "for" | "about" | "costs" | "around" | "under" | "over" | "of" | "only" | "to" | "at" | "is" | "another" | "extra");
        let money = (signed && !argument) || (amount(w) && CURRENCY.contains(&next)) || (CURRENCY.contains(w) && amount(next));
        money && (!works || [ws.get(i + 1), ws.get(i + 2), ws.get(i + 3)].into_iter().flatten().any(|x| each(x)))
    })
}

/// A number above nothing, in digits or in words.
fn amount(w: &str) -> bool {
    const WORDS: &[&str] = &[
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "twelve", "fifteen", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety", "hundred", "thousand", "few", "zwei", "drei",
        "vier", "fünf", "sechs", "sieben", "acht", "neun", "zehn", "zwölf", "fünfzehn", "zwanzig", "dreißig", "vierzig", "fünfzig", "sechzig", "siebzig", "achtzig", "neunzig", "hundert", "tausend",
    ];
    let n = w.trim_end_matches('k');
    WORDS.contains(&w) || (n.starts_with(|c: char| c.is_ascii_digit()) && n.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '–')) && n.chars().any(|c| ('1'..='9').contains(&c)))
}

/// What is asked or said is work on a price, not paying one: "Shall I show 40 € on the label?".
fn works(ws: &[&str]) -> bool {
    ws.iter().any(|w| {
        matches!(
            w.trim_end_matches('s'),
            "show" | "display" | "render" | "format" | "print" | "write" | "round" | "align" | "test" | "rename" | "mock" | "seed" | "validate" | "parse" | "highlight" | "hide" | "translate" | "document" | "read" | "say" | "set" | "zeigen" | "anzeigen"
                | "zeigt" | "schreiben" | "formatieren" | "runden" | "testen" | "setzen" | "steht" | "ändern" | "showing" | "price" | "preis" | "preise"
        )
    })
}

/// The clause says what something has cost: paid already, whatever is asked after it.
fn reported(ws: &[&str]) -> bool {
    ws.iter().enumerate().any(|(i, w)| match *w {
        "cost" => !i.checked_sub(1).is_some_and(|k| matches!(ws[k], "would" | "will" | "could" | "can" | "may" | "might" | "to" | "does" | "do" | "should" | "itd" | "itll" | "not" | "the" | "a" | "extra" | "monthly")),
        "spent" | "costed" | "billed" | "charged" | "saved" | "kostete" | "kosteten" | "gekostet" | "verbraucht" | "ausgegeben" | "gespart" | "bisher" => true,
        "far" => i > 0 && ws[i - 1] == "so",
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zz_try() {
        let Ok(f) = std::env::var("BLIND") else { return };
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
        for (k, want) in [("spends", true), ("not", false)] {
            let all = v[k].as_array().unwrap();
            let bad: Vec<&str> = all.iter().filter_map(|x| x.as_str()).filter(|m| asked(&crate::questions::text_set("t1", "harbour", m, "")) != want).collect();
            println!("TRY {k}: {} of {} wrong", bad.len(), all.len());
            for b in bad {
                println!("  - {b:?}");
            }
        }
    }
}
