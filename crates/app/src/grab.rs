//! Looks for links, and asks servers about them. Lives on tokio's threads.
//!
//! One page or text at a time: a new one ends the one before.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use oxihaul_engine::Cookies;
use oxihaul_grabber::{Checker, Finder, Place, Status, Url};
use oxihaul_protocol::{Answer, LinkPlace, LinkScan, PageScan};
use tokio::task::AbortHandle;
use tokio::time::sleep;

use crate::results::{Findings, Visit};
use crate::ui;
use crate::view;

/// How often the window hears about checked links.
const FAST: Duration = Duration::from_millis(250);
/// The longest list that a page can send, in all its parts.
const MOST_LINKS: usize = 20_000;
/// Lists that aren't complete yet. More than one is rare.
const MOST_SCANS: usize = 4;

/// Where to look for links.
pub enum Source {
    /// What someone pasted: a link to look behind, or a text with links in it.
    Text(String),
    Link(LinkScan),
    /// The whole list of a page.
    Page(PageScan),
}

#[derive(Default)]
pub struct Grabber {
    /// Which search this is. Answers to an older one no longer count.
    number: u64,
    tasks: Vec<AbortHandle>,
    /// What came of each page so far, the oldest first.
    parts: VecDeque<PageScan>,
}

impl Grabber {
    /// Takes a part of a page's links. After the last one, the window opens.
    pub fn take(&mut self, part: PageScan) -> Answer {
        let last = part.last;
        let whole = match self.parts.iter().position(|known| known.id == part.id) {
            Some(place) => {
                let known = &mut self.parts[place];
                let room = MOST_LINKS.saturating_sub(known.links.len());
                known.links.extend(part.links.into_iter().take(room));
                last.then(|| self.parts.remove(place)).flatten()
            }
            None if last => Some(part),
            None => {
                if self.parts.len() >= MOST_SCANS {
                    self.parts.pop_front();
                }
                self.parts.push_back(part);
                None
            }
        };
        if let Some(whole) = whole {
            self.start(Source::Page(whole));
        }
        Answer::Done
    }

    /// Begins to look, and shows that in the window.
    pub fn start(&mut self, source: Source) {
        self.stop();
        self.number += 1;
        let number = self.number;
        // What someone pasted came from the window, which may be closed again.
        let open = !matches!(source, Source::Text(_));
        ui::run(move |ui| ui.begin_grab(number, open));
        let task = tokio::spawn(async move {
            let findings = look(source).await;
            ui::run(move |ui| ui.show_findings(number, findings));
        });
        self.tasks.push(task.abort_handle());
    }

    /// Asks the servers of some links. `number` is the search that found them.
    pub fn check(&mut self, number: u64, visit: &Visit, links: Vec<(usize, Url)>) {
        if number != self.number || links.is_empty() {
            return;
        }
        let Some(checker) = Checker::new(visit.page.clone(), visit.user_agent.as_deref()) else {
            return;
        };
        self.tasks.retain(|task| !task.is_finished());
        let task = tokio::spawn(async move {
            let told = Mutex::new(Vec::new());
            let show = || {
                let news: Vec<(usize, Status)> =
                    std::mem::take(&mut *told.lock().unwrap_or_else(PoisonError::into_inner));
                if !news.is_empty() {
                    ui::run(move |ui| ui.show_statuses(number, news));
                }
            };
            // Many small updates would only slow the window down.
            let show_often = async {
                loop {
                    sleep(FAST).await;
                    show();
                }
            };
            let tell = |index, status| {
                let mut told = told.lock().unwrap_or_else(PoisonError::into_inner);
                told.push((index, status));
            };
            tokio::select! {
                () = checker.check_all(links, tell) => {}
                () = show_often => {}
            }
            show();
        });
        self.tasks.push(task.abort_handle());
    }

    pub fn stop(&mut self) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

async fn look(source: Source) -> Result<Findings, String> {
    match source {
        Source::Text(text) => {
            let text = text.trim();
            if view::is_link(text) {
                let link = LinkScan {
                    url: text.into(),
                    page_url: None,
                    user_agent: None,
                    cookies: None,
                };
                return follow(link).await;
            }
            let text = text.to_owned();
            blocking(move || {
                let mut finder = Finder::new();
                finder.text(&text);
                Ok(Findings {
                    found: finder.finish(),
                    wanted: is_list(&text),
                    ..Findings::default()
                })
            })
            .await
        }
        Source::Link(link) => follow(link).await,
        Source::Page(scan) => blocking(move || sort(scan)).await,
    }
}

/// Whether each line is a link and nothing else.
fn is_list(text: &str) -> bool {
    let mut lines = text.lines().map(str::trim);
    lines.all(|line| line.is_empty() || view::is_link(line))
}

/// A page can have thousands of links.
async fn blocking(
    work: impl FnOnce() -> Result<Findings, String> + Send + 'static,
) -> Result<Findings, String> {
    let done = tokio::task::spawn_blocking(work).await;
    done.unwrap_or_else(|_| Err("Something went wrong.".into()))
}

fn sort(scan: PageScan) -> Result<Findings, String> {
    let page = parse(&scan.url)?;
    let mut finder = Finder::for_page(&page);
    for link in scan.links {
        let place = match link.place {
            LinkPlace::Text => {
                finder.text(&link.url);
                continue;
            }
            LinkPlace::Link => Place::Link,
            LinkPlace::Image => Place::Image,
            LinkPlace::Video => Place::Video,
            LinkPlace::Audio => Place::Audio,
            LinkPlace::Asset => Place::Asset,
        };
        finder.named(&link.url, place, link.name.as_deref());
    }
    Ok(Findings {
        title: scan.title,
        found: finder.finish(),
        wanted: false,
        visit: Visit {
            cookies: scan.cookies.map(|text| (page.clone(), Cookies::new(text))),
            page: Some(page),
            user_agent: scan.user_agent,
        },
    })
}

fn parse(link: &str) -> Result<Url, String> {
    let url = Url::parse(link).ok();
    url.filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or_else(|| "Only http and https links work.".into())
}

/// Finds out whether a link leads to a page or to a file.
async fn follow(link: LinkScan) -> Result<Findings, String> {
    let url = parse(&link.url)?;
    let page = link.page_url.as_deref().and_then(|page| parse(page).ok());
    let checker = Checker::new(page.clone(), link.user_agent.as_deref());
    let checker = checker.ok_or("Something went wrong.")?;
    // The same cookies as after a click, and only on the way there.
    let looked = checker.fetch(&url, link.cookies.as_deref()).await;
    let cookies = link.cookies.map(|text| (url.clone(), Cookies::new(text)));
    let visit = |page| Visit {
        page,
        user_agent: link.user_agent,
        cookies,
    };
    match looked {
        Ok(Some(found)) => Ok(Findings {
            title: found.title,
            visit: visit(Some(found.url)),
            found: found.found,
            wanted: false,
        }),
        Ok(None) => {
            let mut finder = Finder::new();
            finder.link(url.as_str(), Place::Link);
            // Only the file itself, not what its address holds.
            let mut found = finder.finish();
            found.retain(|found| found.url.as_str() == without_fragment(&url));
            Ok(Findings {
                title: String::new(),
                visit: visit(page),
                found,
                wanted: true,
            })
        }
        Err(problem) => Err(match problem {
            Status::Refused => "The page asks for a sign-in, or doesn't allow this.".into(),
            Status::Missing => "This page doesn't exist any more.".into(),
            Status::Busy => "The server has too much to do. Try again later.".into(),
            Status::Failed(code) => format!("The server answered with error {code}."),
            _ => "The server doesn't answer.".into(),
        }),
    }
}

fn without_fragment(url: &Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    url.into()
}

#[cfg(test)]
mod tests {
    use oxihaul_grabber::Group;
    use oxihaul_protocol::PageLink;
    use oxihaul_test_server::{Behaviour, TestServer};

    use super::*;

    fn part(id: &str, links: &[(&str, LinkPlace)], last: bool) -> PageScan {
        let links = links.iter().map(|(url, place)| PageLink {
            url: (*url).into(),
            place: *place,
            name: None,
        });
        PageScan {
            id: id.into(),
            url: "https://a.test/page".into(),
            title: "Page".into(),
            user_agent: None,
            cookies: Some("c=1".into()),
            links: links.collect(),
            last,
        }
    }

    #[test]
    fn unfinished_lists_do_not_pile_up() {
        let mut grabber = Grabber::default();
        for id in 0..10 {
            let link = [("https://a.test/a.zip", LinkPlace::Link)];
            assert_eq!(
                grabber.take(part(&id.to_string(), &link, false)),
                Answer::Done
            );
        }
        assert_eq!(grabber.parts.len(), MOST_SCANS);
        let many = vec![("https://a.test/a.zip", LinkPlace::Link); MOST_LINKS];
        grabber.take(part("9", &many, false));
        assert_eq!(grabber.parts.back().unwrap().links.len(), MOST_LINKS);
    }

    #[test]
    fn a_page_keeps_what_the_browser_knows() {
        let scan = part(
            "1",
            &[
                ("https://a.test/show?id=1", LinkPlace::Image),
                ("'http:\\/\\/b.test\\/c.zip'", LinkPlace::Text),
                ("javascript:alert(1)", LinkPlace::Link),
            ],
            true,
        );
        let findings = sort(scan).unwrap();
        assert_eq!(findings.title, "Page");
        assert_eq!(findings.found.len(), 2);
        assert_eq!(findings.found[0].group, Group::Images);
        assert_eq!(findings.found[1].url.as_str(), "http://b.test/c.zip");
        assert!(findings.visit.cookies.is_some());
    }

    #[tokio::test]
    async fn a_pasted_link_can_be_a_page_or_a_file() {
        let server = TestServer::start().await;
        let html = "<title>Files</title><a href=/b.zip>b</a>";
        let page = server.add("/page", Behaviour::page(html));
        let file = server.add("/get", Behaviour::new(1 << 40)) + "?u=http%3A%2F%2Fa.test%2Fb";
        let findings = look(Source::Text(format!(" {page}\n"))).await.unwrap();
        assert_eq!(
            (findings.title.as_str(), findings.found.len()),
            ("Files", 1)
        );
        assert_eq!(findings.visit.page.unwrap().as_str(), page);
        let findings = look(Source::Text(file.clone())).await.unwrap();
        assert_eq!(findings.found.len(), 1);
        assert_eq!(findings.found[0].url.as_str(), file);
        let gone = look(Source::Text(server.url("/gone"))).await;
        assert_eq!(gone.unwrap_err(), "This page doesn't exist any more.");

        let text = format!("one {page}.zip and\r\nhttps://a.test/c.zip");
        let findings = look(Source::Text(text)).await.unwrap();
        assert_eq!((findings.found.len(), findings.wanted), (2, false));

        // A list keeps its order, and also what doesn't look like a file.
        let list = "https://a.test/get?id=2\r\n\r\n https://a.test/c.zip \nhttps://b.test/1\n";
        let findings = look(Source::Text(list.into())).await.unwrap();
        let links: Vec<_> = findings.found.iter().map(|one| one.url.as_str()).collect();
        let expected = [
            "https://a.test/get?id=2",
            "https://a.test/c.zip",
            "https://b.test/1",
        ];
        assert_eq!(links, expected);
        assert!(findings.wanted);
    }

    #[tokio::test]
    async fn a_link_behind_a_sign_in_gets_its_cookies() {
        let server = TestServer::start().await;
        let private = Behaviour {
            needs_cookie: Some("s=1".into()),
            ..Behaviour::page("<a href=a.zip>a</a>")
        };
        let link = |cookies: Option<&str>| LinkScan {
            url: server.url("/private"),
            page_url: Some(server.url("/")),
            user_agent: Some("Browser/1".into()),
            cookies: cookies.map(str::to_owned),
        };
        server.add("/private", private);
        assert!(look(Source::Link(link(None))).await.is_err());
        let findings = look(Source::Link(link(Some("s=1")))).await.unwrap();
        assert_eq!(findings.found.len(), 1);
        let asked = &server.stats("/private").requests[1];
        assert_eq!(asked.headers["user-agent"], "Browser/1");
        assert_eq!(asked.headers["referer"], server.url("/"));
    }
}
