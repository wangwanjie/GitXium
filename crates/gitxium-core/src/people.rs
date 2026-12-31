//! Who wrote the commits of a history: the ways one person is written are put together, and it is known which one is the
//! user.

use std::collections::HashMap;

use crate::{error::Result, repo::Repository};

/// An author as commits name them, with the number of these commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub name: String,
    pub email: String,
    pub commits: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Person {
    /// The name most of the commits have.
    pub name: String,
    /// As `.mailmap` has it.
    pub email: String,
    pub commits: usize,
    /// Somebody else has the same name.
    pub shares_name: bool,
    /// What the filter of a history has to be given as authors to find exactly these commits.
    pub conditions: Vec<String>,
    /// All ways the person is written, as name and address.
    pub written: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct People {
    /// The user, even without a commit; `None` when it is not configured who that is.
    pub me: Option<Person>,
    /// Everybody else, those with the most commits first.
    pub others: Vec<Person>,
}

impl People {
    pub fn all(&self) -> impl Iterator<Item = &Person> {
        self.me.iter().chain(&self.others)
    }
}

/// Who somebody is, whatever the name: the address, or the name where there is none.
fn key(name: &str, email: &str) -> String {
    let email = email.trim().to_lowercase();
    if email.is_empty() {
        format!("\0{}", name.to_lowercase())
    } else {
        email
    }
}

/// A condition for an address. Without brackets it would also find longer addresses that contain it.
fn of_email(email: &str) -> String {
    if email.contains([' ', '\t', ';', '；', '<', '>']) {
        // The filter would take it apart
        email.replace([';', '；'], " ")
    } else {
        format!("<{email}>")
    }
}

/// `Ada Lovelace <ada@example.com>`, with either part missing.
fn read_contact(line: &str) -> Option<(String, String)> {
    let (name, email) = line.rsplit_once('<')?;
    Some((name.trim_end().to_owned(), email.strip_suffix('>')?.to_owned()))
}

impl Repository {
    /// Puts together who is written differently, by `.mailmap` and by the address. Starts two processes however many
    /// there are.
    pub fn people(&self, written: &[Written]) -> Result<People> {
        let own = self.identity_info()?;
        let value = |known: Option<crate::identity::Sourced>| known.map(|known| known.value);
        let own = (
            value(own.name).unwrap_or_default(),
            value(own.email).unwrap_or_default(),
        );
        let has_own = own != Default::default();
        let mut contacts: Vec<(String, String)> = written
            .iter()
            .map(|author| (author.name.clone(), author.email.clone()))
            .collect();
        contacts.push(own.clone());
        let mapped = self.mapped(&contacts);
        let own_key = key(&mapped[written.len()].0, &mapped[written.len()].1);

        let mut places: HashMap<String, usize> = HashMap::new();
        let mut found: Vec<(Person, HashMap<&str, usize>)> = vec![];
        // An address may belong to several people who are told apart by their names
        let mut users: HashMap<String, Vec<usize>> = HashMap::new();
        for (author, (name, email)) in written.iter().zip(&mapped) {
            let place = *places.entry(key(name, email)).or_insert_with(|| {
                let person = Person {
                    email: email.clone(),
                    ..Person::default()
                };
                found.push((person, HashMap::new()));
                found.len() - 1
            });
            let (person, names) = &mut found[place];
            person.commits += author.commits;
            person.written.push((author.name.clone(), author.email.clone()));
            *names.entry(name).or_default() += author.commits;
            let users = users.entry(author.email.to_lowercase()).or_default();
            if !users.contains(&place) {
                users.push(place);
            }
        }
        let mut all: Vec<Person> = found
            .into_iter()
            .map(|(mut person, names)| {
                let usual = names.into_iter().max_by(|one, other| {
                    let by_name = other.0.cmp(one.0);
                    one.1.cmp(&other.1).then(by_name)
                });
                person.name = usual.map_or_else(String::new, |(name, _)| name.to_owned());
                for (name, email) in &person.written {
                    let is_shared = users[&email.to_lowercase()].len() > 1;
                    let condition = match (email.trim().is_empty(), is_shared) {
                        (true, _) => name.replace([';', '；'], " "),
                        (false, false) => of_email(&email.to_lowercase()),
                        (false, true) => {
                            format!("{} {}", name.replace([';', '；'], " "), of_email(email))
                        }
                    };
                    if !person.conditions.contains(&condition) {
                        person.conditions.push(condition);
                    }
                }
                person
            })
            .collect();

        let me = has_own.then(|| {
            let mut me = places.get(&own_key).map_or_else(
                || Person {
                    name: own.0.clone(),
                    email: own.1.clone(),
                    ..Person::default()
                },
                |place| std::mem::take(&mut all[*place]),
            );
            // Easier to read, and still right for somebody else the filter is given to
            let plain = of_email(&own.1.to_lowercase());
            let is_plain = !own.1.is_empty();
            me.conditions.retain(|condition| !is_plain || *condition != plain);
            me.conditions.insert(0, "me".into());
            me
        });
        all.retain(|person| person.commits > 0);
        all.sort_by(|one, other| {
            let by_name = one
                .name
                .cmp(&other.name)
                .then_with(|| one.email.cmp(&other.email));
            other.commits.cmp(&one.commits).then(by_name)
        });
        let mut names: HashMap<String, usize> = HashMap::new();
        for person in me.iter().chain(&all) {
            *names.entry(person.name.to_lowercase()).or_default() += 1;
        }
        for person in &mut all {
            person.shares_name = names[&person.name.to_lowercase()] > 1;
        }
        Ok(People { me, others: all })
    }

    /// The contacts as `.mailmap` has them; as they are where Git cannot tell.
    fn mapped(&self, contacts: &[(String, String)]) -> Vec<(String, String)> {
        // Git gives up at the first one it cannot read
        let is_readable =
            |(_, email): &&(String, String)| !email.trim().is_empty() && !email.contains(['<', '>', '\n']);
        let mut input = String::new();
        for (name, email) in contacts.iter().filter(is_readable) {
            input.push_str(&format!("{} <{email}>\n", name.replace(['<', '>', '\n'], " ")));
        }
        let mut mapped = contacts.to_vec();
        if input.is_empty() {
            return mapped;
        }
        let output = self.git().args(["check-mailmap", "--stdin"]).stdin(input).run();
        let Ok(output) = output else {
            return mapped;
        };
        let text = output.text();
        let lines: Vec<&str> = text.lines().collect();
        let wanted = mapped.iter_mut().filter(|contact| is_readable(&&**contact));
        let wanted: Vec<_> = wanted.collect();
        if wanted.len() == lines.len() {
            for (contact, line) in wanted.into_iter().zip(lines) {
                if let Some(known) = read_contact(line) {
                    *contact = known;
                }
            }
        }
        mapped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{runner::Cancel, runner::trace, search::HistoryFilter, testing::TestRepo};

    fn written(authors: &[(&str, &str, usize)]) -> Vec<Written> {
        let authors = authors.iter().map(|(name, email, commits)| Written {
            name: (*name).into(),
            email: (*email).into(),
            commits: *commits,
        });
        authors.collect()
    }

    fn short(person: &Person) -> (&str, &str, usize) {
        (&person.name, &person.email, person.commits)
    }

    #[test]
    fn one_person_has_many_ways_to_be_written() {
        let repo = TestRepo::new();
        repo.git(&["config", "user.email", "me@example.com"]);
        repo.write(".mailmap", "Ada Lovelace <ada@example.com> <ada@old.example>\n");
        let authors = written(&[
            ("Ada", "ada@old.example", 3),
            ("Ada Lovelace", "Ada@Example.com", 2),
            ("李雷", "li@example.com", 4),
            ("李雷", "li@elsewhere.example", 1),
            ("Old Me", "me@example.com", 1),
            ("Nobody", "", 2),
        ]);
        let (people, commands) = trace::during(repo.path(), || repo.repo.people(&authors).unwrap());
        assert!(commands.len() <= 2, "{commands:?}");
        let me = people.me.as_ref().unwrap();
        assert_eq!(short(me), ("Old Me", "me@example.com", 1));
        assert_eq!(me.conditions, ["me"]);
        let others: Vec<_> = people.others.iter().map(short).collect();
        assert_eq!(
            others,
            [
                ("Ada Lovelace", "ada@example.com", 5),
                ("李雷", "li@example.com", 4),
                ("Nobody", "", 2),
                ("李雷", "li@elsewhere.example", 1),
            ]
        );
        let shared: Vec<bool> = people.others.iter().map(|person| person.shares_name).collect();
        assert_eq!(shared, [false, true, false, true]);
        assert_eq!(
            people.others[0].conditions,
            ["<ada@old.example>", "<ada@example.com>"]
        );
        assert_eq!(people.others[2].conditions, ["Nobody"]);
    }

    #[test]
    fn a_shared_address_is_told_apart_by_the_name() {
        let repo = TestRepo::new();
        repo.write(
            ".mailmap",
            "Ada <ada@x.org> Ada <build@x.org>\nBob <bob@x.org> Bob <build@x.org>\n",
        );
        let authors = written(&[("Ada", "build@x.org", 1), ("Bob", "build@x.org", 1)]);
        let people = repo.repo.people(&authors).unwrap();
        assert_eq!(people.others[0].conditions, ["Ada <build@x.org>"]);
        assert_eq!(people.others[1].conditions, ["Bob <build@x.org>"]);
    }

    #[test]
    fn the_conditions_find_as_many_commits_as_were_counted() {
        let repo = TestRepo::new();
        let mut counts: HashMap<(&str, &str), usize> = HashMap::new();
        for (ix, author) in [
            ("Ada", "a@x.org"),
            ("Ann", "aa@x.org"),
            ("Ada L.", "A@x.org"),
            ("Tail", "a@x.org.example"),
        ]
        .into_iter()
        .enumerate()
        {
            repo.write("a", ix.to_string());
            repo.git(&["add", "-A"]);
            let text = format!("--author={} <{}>", author.0, author.1);
            repo.git(&["commit", "-qm", "x", &text]);
            *counts.entry(author).or_default() += 1;
        }
        let authors: Vec<Written> = counts
            .iter()
            .flat_map(|((name, email), count)| written(&[(name, email, *count)]))
            .collect();
        let people = repo.repo.people(&authors).unwrap();
        assert_eq!(people.others.len(), 3);
        for person in &people.others {
            let filter = HistoryFilter {
                authors: person.conditions.clone(),
                ..HistoryFilter::default()
            };
            let mut hits = 0;
            repo.repo
                .search_history(&filter, &Cancel::new(), &mut |_| {
                    hits += 1;
                    true
                })
                .unwrap();
            assert_eq!(hits, person.commits, "{person:?}");
        }
    }

    #[test]
    fn without_an_identity_nobody_is_the_user() {
        let repo = TestRepo::new();
        repo.git(&["config", "user.name", ""]);
        repo.git(&["config", "user.email", ""]);
        let people = repo.repo.people(&written(&[("Ada", "a@x.org", 1)])).unwrap();
        assert!(people.me.is_none());
        assert_eq!(people.others.len(), 1);
        assert_eq!(repo.repo.people(&[]).unwrap(), People::default());
    }
}
