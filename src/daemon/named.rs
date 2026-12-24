//! Which PR a name means that somebody typed (`tower pr hold`, `tower pr unhold`): its key (`owner/repo#12`), its link,
//! `repo#12`, or `#12`. GitHub takes a repo in any case, so the names here are compared without it. Where a name fits
//! more than one PR, all of them are given: a hold is on each until they say which one they mean.

use crate::prs::{Pr, Prs};

/// The repo that a name gives.
#[derive(Debug, Clone, PartialEq)]
pub enum Repo {
    /// `owner/repo`.
    Whole(String),
    /// `repo`: one that is known by it.
    Name(String),
    /// None: only the PR's number.
    No,
}

/// A PR that a name means.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// Its key, as the tower knows it.
    Known(String),
    /// The tower doesn't know it yet: its repo and its number.
    Ahead(String, u64),
}

impl Target {
    pub fn key(&self) -> String {
        match self {
            Target::Known(k) => k.clone(),
            Target::Ahead(repo, n) => crate::prs::key(repo, *n),
        }
    }
}

/// How a PR is named, for whoever has to say it again.
pub const HOW: &str = "its key (owner/repo#12), its link, or #12";

/// `text` as the name of one PR. None: it is none.
pub fn parse(text: &str) -> Option<(Repo, u64)> {
    let t = text.trim().trim_end_matches([',', ';', '.', ':']);
    if !t.contains(char::is_whitespace)
        && let Some((repo, n)) = crate::prs::links(t).into_iter().next()
    {
        return Some((Repo::Whole(repo), n));
    }
    let number = |s: &str| s.trim().parse::<u64>().ok().filter(|n| *n > 0);
    // ("PR #12", "PR shop#12".)
    let t = match t.split_once(char::is_whitespace) {
        Some((pr, rest)) if pr.eq_ignore_ascii_case("pr") => rest.trim(),
        _ => t,
    };
    if let Some((before, n)) = t.rsplit_once('#') {
        let before = before.trim();
        return match number(n)? {
            n if before.is_empty() || before.eq_ignore_ascii_case("pr") => Some((Repo::No, n)),
            n => repo(before).map(|r| (r, n)),
        };
    }
    if let Some(n) = number(t) {
        return Some((Repo::No, n));
    }
    // ("owner/repo/12", "owner/repo/pull/12".)
    let (before, n) = t.rsplit_once('/')?;
    match (repo(before.strip_suffix("/pull").unwrap_or(before))?, number(n)?) {
        (Repo::Whole(r), n) => Some((Repo::Whole(r), n)),
        _ => None,
    }
}

fn repo(s: &str) -> Option<Repo> {
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    match s.split_once('/') {
        Some((owner, name)) => (ok(owner) && ok(name)).then(|| Repo::Whole(s.into())),
        None => ok(s).then(|| Repo::Name(s.into())),
    }
}

/// The PRs that `text` means. A number alone is the caller's own open one (`from`); else those of its `space` (none
/// there: any), and the one of the repo it runs in (`here`), which may not be known yet. Err: none, and why.
pub fn find(prs: &Prs, text: &str, from: Option<&str>, space: Option<&str>, here: &dyn Fn() -> Option<String>) -> Result<Vec<Target>, String> {
    if let Some(e) = prs.unread() {
        return Err(format!("the tower's file of its PRs can't be read ({e}): say it again once it can"));
    }
    let Some((repo, n)) = parse(text) else { return Err(format!("\"{}\" names no PR: give {HOW}", text.trim())) };
    let all = prs.list();
    let known = |is: &dyn Fn(&Pr) -> bool| all.iter().filter(|p| p.number == n && is(p)).map(|p| Target::Known(p.key())).collect::<Vec<_>>();
    // (In two spellings here, it is both.)
    let of_repo = |r: &str| match known(&|p| p.repo.eq_ignore_ascii_case(r)) {
        l if l.is_empty() => vec![Target::Ahead(all.iter().find(|p| p.repo.eq_ignore_ascii_case(r)).map_or(r, |p| &p.repo).to_string(), n)],
        l => l,
    };
    let fits: Vec<Target> = match repo {
        Repo::Whole(r) => of_repo(&r),
        Repo::Name(name) => {
            let is_it = |r: &str| r.rsplit('/').next().is_some_and(|last| last.eq_ignore_ascii_case(&name));
            let mut repos: Vec<String> = vec![];
            for r in all.iter().map(|p| p.repo.clone()).chain(here()).filter(|r| is_it(r)) {
                if !repos.iter().any(|have| have.eq_ignore_ascii_case(&r)) {
                    repos.push(r);
                }
            }
            repos.iter().flat_map(|r| of_repo(r)).collect()
        }
        Repo::No => {
            let own = known(&|p| p.open() && from.is_some_and(|f| p.session == f.trim()));
            if own.is_empty() {
                let near = known(&|p| p.open() && space.is_some() && p.space.as_deref().map(str::to_lowercase) == space.map(str::to_lowercase));
                let mut l = if near.is_empty() { known(&|p| p.open()) } else { near };
                l.extend(here().map(|r| of_repo(&r)).unwrap_or_default());
                l
            } else {
                own
            }
        }
    };
    let mut l: Vec<Target> = vec![];
    fits.into_iter().for_each(|t| if !l.contains(&t) { l.push(t) });
    if l.is_empty() {
        return Err(format!("which repo it is in isn't clear: name the repo (owner/repo#{n}), or give its link"));
    }
    Ok(l)
}

/// The PRs and the user's words in what was typed after `tower pr hold` (`tower pr unhold`).
#[derive(Debug, Default, PartialEq)]
pub struct Typed {
    /// The PRs: the first ones, up to the first word. The first of all is always meant as one.
    pub prs: Vec<String>,
    pub words: Vec<String>,
    /// These stand among the words and look like a PR: no part of what they said, and not clear.
    pub stray: Vec<String>,
}

pub fn typed(args: &[String]) -> Typed {
    // ("#61,#62" is two.)
    let args: Vec<&str> = args
        .iter()
        .flat_map(|a| {
            let parts: Vec<&str> = a.split(',').map(str::trim).filter(|p| !p.is_empty()).collect();
            if parts.iter().all(|p| parse(p).is_some()) { parts } else { vec![a.trim()] }
        })
        .filter(|a| !a.is_empty())
        .collect();
    let mut t = Typed::default();
    for (i, a) in args.iter().enumerate() {
        let is_pr = parse(a).is_some();
        let joins = ["and", "&", "+", "und"].contains(&a.to_lowercase().as_str()) && args.get(i + 1).is_some_and(|b| parse(b).is_some());
        match () {
            _ if i == 0 || t.words.is_empty() && is_pr => t.prs.push(a.to_string()),
            _ if t.words.is_empty() && joins => {}
            // (A number alone may be any: "after 5 days".)
            _ if is_pr && a.parse::<u64>().is_err() => t.stray.push(a.to_string()),
            _ => t.words.push(a.to_string()),
        }
    }
    let mut seen = vec![];
    t.prs.retain(|p| !seen.contains(p) && { seen.push(p.clone()); true });
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_name_is_read_as_people_write_it() {
        let whole = |r: &str| Repo::Whole(r.into());
        let name = |r: &str| Repo::Name(r.into());
        for (text, want) in [
            ("acme/web#7", Some((whole("acme/web"), 7))),
            ("Acme/Web#7,", Some((whole("Acme/Web"), 7))),
            ("https://github.com/acme/web/pull/7/files", Some((whole("acme/web"), 7))),
            ("github.com/acme/web/pull/7", Some((whole("acme/web"), 7))),
            ("acme/web/pull/7", Some((whole("acme/web"), 7))),
            ("acme/web/7", Some((whole("acme/web"), 7))),
            ("web#7", Some((name("web"), 7))),
            ("web #7", Some((name("web"), 7))),
            ("PR web#7", Some((name("web"), 7))),
            ("#7", Some((Repo::No, 7))),
            (" 7 ", Some((Repo::No, 7))),
            ("PR #7", Some((Repo::No, 7))),
            ("pr 7", Some((Repo::No, 7))),
            ("PR#7", Some((Repo::No, 7))),
            ("web/7", None),
            ("#0", None),
            ("web#", None),
            ("not before acme/web#7", None),
            ("not before https://github.com/acme/web/pull/7 is in", None),
            ("#6 #7", None),
            ("yet", None),
            ("", None),
        ] {
            assert_eq!(parse(text), want, "{text:?}");
        }
    }

    fn store(name: &str) -> (std::path::PathBuf, Prs) {
        let file = std::env::temp_dir().join(format!("tower-named-{name}-{}.json", std::process::id()));
        let pr = |repo: &str, n: u64, session: &str, space: &str, state: &str| json!({ "repo": repo, "number": n, "session": session, "space": space, "state": state });
        let all = [
            pr("acme/web", 7, "t1", "Shop", "open"),
            pr("acme/api", 7, "t2", "Docs", "open"),
            pr("acme/app", 7, "t3", "Docs", "open"),
            pr("acme/api", 8, "t2", "Docs", "open"),
            pr("acme/web", 9, "t1", "Shop", "merged"),
            pr("yard/app", 12, "t4", "Yard", "open"),
        ];
        std::fs::write(&file, json!({ "prs": all }).to_string()).unwrap();
        let prs = Prs::at(file.clone(), "/usr/bin/false".into());
        (file, prs)
    }

    /// The user's word is about one PR: found whatever the case, and by its repo's name alone. Where more than one fits,
    /// all of them are meant until they say which; one that isn't known yet is said to be so, with its repo.
    #[test]
    fn a_pr_is_found_by_any_of_its_names() {
        let (file, prs) = store("found");
        let (web, yard) = (Some("acme/web"), Some("yard/app"));
        for (text, from, space, here, want) in [
            // Its key, its link, in any case.
            ("acme/api#7", Some("t1"), Some("Shop"), None, "acme/api#7"),
            ("Acme/API#7", None, None, None, "acme/api#7"),
            ("https://github.com/ACME/web/pull/9", None, None, None, "acme/web#9"),
            // Its repo's name, when only one repo has it.
            ("web#7", None, None, None, "acme/web#7"),
            ("WEB #7", None, None, None, "acme/web#7"),
            ("web#10", None, None, None, "acme/web#10?"),
            // Two repos have it: both, whether that PR is known there or not.
            ("app#7", None, None, None, "acme/app#7 yard/app#7?"),
            ("app#12", None, None, None, "acme/app#12? yard/app#12"),
            ("app#30", None, None, None, "acme/app#30? yard/app#30?"),
            ("web#7", None, None, Some("yard/web"), "acme/web#7 yard/web#7?"),
            // Its number: the caller's own, else its space's, else any; and the one of the repo it runs in.
            ("#7", Some("t1"), Some("Docs"), yard, "acme/web#7"),
            ("#7", Some("t9"), Some("shop"), web, "acme/web#7"),
            ("#7", Some("t9"), Some("Docs"), None, "acme/api#7 acme/app#7"),
            ("7", None, None, None, "acme/web#7 acme/api#7 acme/app#7"),
            ("8", Some("t9"), Some("Shop"), None, "acme/api#8"),
            ("8", Some("t9"), Some("Shop"), web, "acme/api#8 acme/web#8?"),
            ("#40", Some("t9"), None, web, "acme/web#40?"),
            ("#9", Some("t1"), Some("Shop"), web, "acme/web#9"),
            // Not known, and its whole name says which it is, as the tower spells that repo.
            ("acme/web#10", Some("t1"), None, None, "acme/web#10?"),
            ("ACME/Web#10", None, None, None, "acme/web#10?"),
            ("Oars/Beds#3", None, None, None, "Oars/Beds#3?"),
            // Which one it is isn't clear, or it is no PR.
            ("#9", Some("t1"), Some("Shop"), None, "which repo it is in isn't clear: name the repo (owner/repo#9), or give its link"),
            ("beds#3", None, None, web, "which repo it is in isn't clear: name the repo (owner/repo#3), or give its link"),
            ("web/7", None, None, None, "\"web/7\" names no PR: give its key (owner/repo#12), its link, or #12"),
        ] {
            let got = find(&prs, text, from, space, &|| here.map(String::from)).map_or_else(
                |e| e,
                |l| l.iter().map(|t| format!("{}{}", t.key(), if matches!(t, Target::Ahead(..)) { "?" } else { "" })).collect::<Vec<_>>().join(" "),
            );
            let sorted = |s: &str| if s.contains(' ') && !s.contains("PR") && !s.contains("which") { let mut l: Vec<&str> = s.split(' ').collect(); l.sort(); l.join(" ") } else { s.to_string() };
            assert_eq!(sorted(&got), sorted(want), "{text} from {from:?} in {space:?}, run in {here:?}");
        }
        std::fs::remove_file(&file).unwrap();
        // While the PRs aren't known, nothing is guessed about them.
        std::fs::write(&file, "{").unwrap();
        let e = find(&Prs::at(file.clone(), "/usr/bin/false".into()), "acme/web#7", None, None, &|| None).unwrap_err();
        assert!(e.starts_with("the tower's file of its PRs can't be read"), "{e}");
        std::fs::remove_file(&file).unwrap();
    }

    /// Each PR of the command is one; what looks like a PR is never a part of the user's words.
    #[test]
    fn the_prs_of_a_command_are_no_part_of_the_words() {
        for (args, prs, words, stray) in [
            ("o/app#61", "o/app#61", "", ""),
            ("o/app#61|o/app#62", "o/app#61 o/app#62", "", ""),
            ("#61,|#62|and|63", "#61 #62 63", "", ""),
            ("#61,#62", "#61 #62", "", ""),
            ("o/app#61|o/app#61", "o/app#61", "", ""),
            ("o/app#61|not|yet", "o/app#61", "not yet", ""),
            ("o/app#61|and|then|wait", "o/app#61", "and then wait", ""),
            ("o/app#61|wait|5|days", "o/app#61", "wait 5 days", ""),
            ("o/app#61|not before o/app#62 is in", "o/app#61", "not before o/app#62 is in", ""),
            ("o/app#61|fixed|in|#62", "o/app#61", "fixed in", "#62"),
            ("o/app#61|not|yet|https://github.com/o/app/pull/62", "o/app#61", "not yet", "https://github.com/o/app/pull/62"),
            // The first one is meant as a PR, whatever it is: whoever looks it up says that it is none.
            ("app/61|#62", "app/61 #62", "", ""),
        ] {
            let list = |s: &str, by: char| s.split(by).filter(|x| !x.is_empty()).map(String::from).collect::<Vec<_>>();
            let t = typed(&list(args, '|'));
            assert_eq!((t.prs, t.words.join(" "), t.stray), (list(prs, ' '), words.to_string(), list(stray, ' ')), "{args}");
        }
    }
}
