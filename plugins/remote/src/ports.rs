//! Opens the pages of programs that run where the projects are.
//!
//! Such a program listens at a port there, and the browser runs here. So a port here
//! stands for that one: what comes in goes there over the connection that the window has
//! anyway.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    fmt,
    net::{Ipv4Addr, TcpListener},
    rc::{Rc, Weak},
};

use retrowork_host::{
    Route,
    place::Place,
    work::{Link, Lost, Never, Told, Work, Works},
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DesktopRequest, MenuId, NamePart, NameRequest, Tone, host::Running,
};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::carry::{self, End, socket};

/// Opens an address that means a program where the projects are.
pub(crate) const BROWSE: &str = "remote.browse";
const FORWARD: &str = "remote.forward-port";

const LOCALHOST: &str = "localhost";

/// A port that can be reached from there.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct There {
    /// The computer that has it, as it is known there.
    host: String,
    port: u16,
}

impl There {
    /// A port of the other computer itself.
    fn own(port: u16) -> Self {
        let host = LOCALHOST.into();
        Self { host, port }
    }

    /// What a program there connects with.
    pub fn address(&self) -> (&str, u16) {
        (&self.host, self.port)
    }

    /// Reads `8080`, or `db:5432` for a computer that the other one knows.
    pub fn read(text: &str) -> Option<Self> {
        let text = text.trim();
        let (host, port) = text.rsplit_once(':').unwrap_or((LOCALHOST, text));
        let port = port.parse().ok().filter(|port| *port > 0)?;
        let is_name = !host.is_empty() && !host.contains(char::is_whitespace);
        is_name.then(|| Self {
            host: host.into(),
            port,
        })
    }
}

impl fmt::Display for There {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.host {
            LOCALHOST => write!(formatter, "{}", self.port),
            host => write!(formatter, "{host}:{}", self.port),
        }
    }
}

/// Lets a port here stand for one there, for as long as the window wants.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct StandForPort(There);

impl Work for StandForPort {
    const NAME: &'static str = "stand for a port";
    type Request = Never;
    /// The number that the port has here.
    type Event = u16;
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Never, u16>) -> Self::Answer {
        let route = (place.shared::<Route>().next()).ok_or("there is no other computer")?;
        let listen = |port| TcpListener::bind((Ipv4Addr::LOCALHOST, port));
        // Pages can name their own port, so the same number is best.
        let listener =
            (listen(self.0.port).or_else(|_| listen(0))).map_err(|error| error.to_string())?;
        let here = listener.local_addr().map_err(|error| error.to_string())?;
        link.tell(here.port());
        let incoming = listener.incoming().map(|stream| stream.map(socket));
        carry::each_caller(link.requests(), &listener, incoming, |stream| {
            carry::connect(stream, route, End::Port(self.0.clone()), link.over());
        })
        .map_err(|error| error.to_string())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

pub(crate) fn works(works: &mut Works) {
    works.add::<StandForPort>();
}

/// The ports here that stand for others.
pub(crate) struct Ports {
    name: String,
    known: RefCell<BTreeMap<There, Port>>,
}

struct Port {
    /// Its number here, once it is known.
    here: Option<u16>,
    /// What to do then.
    waiting: Vec<Wish>,
    _stands: Running,
}

/// What the user wants of a port.
#[derive(Clone)]
pub(crate) enum Wish {
    /// To see this address in the browser.
    Browse(Url),
    /// To know its number here.
    Tell,
    /// To find its number in the Output when it is needed.
    Note,
}

/// The port that an address means if a program where the projects are has printed it.
pub(crate) fn port_there(address: &Url) -> Option<u16> {
    let is_there = match address.host()? {
        Host::Domain(name) => name == "localhost" || name.ends_with(".localhost"),
        Host::Ipv4(address) => address.is_loopback() || address.is_unspecified(),
        Host::Ipv6(address) => address.is_loopback() || address.is_unspecified(),
    };
    address.port_or_known_default().filter(|_| is_there)
}

/// The same address at another port of this computer.
fn at_port(address: &Url, port: u16) -> Option<Url> {
    let mut address = address.clone();
    // A server can tell `app.localhost` from others, and browsers find it here as well.
    if !matches!(address.host(), Some(Host::Domain(_))) {
        address.set_host(Some("localhost")).ok()?;
    }
    address.set_port(Some(port)).ok()?;
    Some(address)
}

pub(crate) fn contribute(
    name: &str,
    menu: &MenuId,
    cx: &mut ActivationContext<'_>,
) -> Result<Rc<Ports>, ActivationError> {
    let ports = Rc::new(Ports {
        name: name.to_owned(),
        known: RefCell::default(),
    });
    let browsing = Rc::clone(&ports);
    let command =
        CommandDefinition::new(CommandId::literal(BROWSE), "Open an Address", move |cx| {
            let address = Url::parse(cx.string_arg("address")?);
            let address = address.map_err(|error| CommandError::failed(error.to_string()))?;
            match port_there(&address) {
                Some(port) => browsing.want(There::own(port), Wish::Browse(address), cx),
                None => (cx.shell).ask_desktop(DesktopRequest::BrowseHere(address.into())),
            }
            Ok(())
        });
    cx.register_command(command.requires_arguments())?;
    cx.provide(Rc::new(retrowork_platform::AddressCommand(
        CommandId::literal(BROWSE),
    )))?;

    let title = "Forward a Port…";
    let command = CommandId::literal(FORWARD);
    let forwarding = Rc::clone(&ports);
    cx.command(command.clone(), title, move |cx| {
        let Ok(port) = cx.string_arg("name") else {
            cx.shell.ask_name(NameRequest {
                kind: "forward-port",
                title: "Forward a port".into(),
                detail: format!(
                    "A port of {}, such as 8080, or one that it reaches, such as db:5432:",
                    forwarding.name
                ),
                confirm: "Forward",
                name: String::new(),
                selected: NamePart::All,
                problem: None,
                is_secret: false,
                cancel: None,
                command: CommandId::literal(FORWARD),
                args: serde_json::Map::new(),
            });
            return Ok(());
        };
        let port = There::read(port);
        let port = port.ok_or_else(|| CommandError::failed("Type a number from 1 to 65535"))?;
        forwarding.want(port, Wish::Tell, cx);
        Ok(())
    })?;
    cx.command_keywords(&command, &["ssh", "tunnel", "localhost", "web"])?;
    cx.menu_item(menu.clone(), "forward-port", title, command, None, 5)?;
    Ok(ports)
}

impl Ports {
    /// Does something with the port here that stands for `port`, as soon as there is one.
    pub fn want(self: &Rc<Self>, port: There, wish: Wish, cx: &mut CommandContext<'_>) {
        if let Some(known) = self.known.borrow_mut().get_mut(&port) {
            match known.here {
                Some(here) => self.fulfil(wish, &port, here, cx),
                None => known.waiting.push(wish),
            }
            return;
        }
        let ports: Weak<Self> = Rc::downgrade(self);
        let (work, there) = (StandForPort(port.clone()), port.clone());
        let stands = (cx.services.own_host()).start(work, move |told, cx| {
            let Some(ports) = ports.upgrade() else {
                return;
            };
            match told {
                Told::Event(here) => {
                    let waiting = ports.known.borrow_mut().get_mut(&there).map(|known| {
                        known.here = Some(here);
                        std::mem::take(&mut known.waiting)
                    });
                    for wish in waiting.into_iter().flatten() {
                        ports.fulfil(wish, &there, here, cx);
                    }
                }
                Told::Ended(ended) => {
                    ports.known.borrow_mut().remove(&there);
                    if let Err(reason) = ended {
                        (cx.shell).report_failure(format!("Cannot forward port {there}: {reason}"));
                    }
                }
            }
        });
        let port_here = Port {
            here: None,
            waiting: vec![wish],
            _stands: stands,
        };
        self.known.borrow_mut().insert(port, port_here);
    }

    fn fulfil(&self, wish: Wish, port: &There, here: u16, cx: &mut CommandContext<'_>) {
        let known = || format!("Port {port} of {} is localhost:{here} here", self.name);
        match wish {
            Wish::Browse(address) => {
                if let Some(address) = at_port(&address, here) {
                    (cx.shell).ask_desktop(DesktopRequest::BrowseHere(address.into()));
                }
            }
            Wish::Tell => cx.shell.set_status(known()),
            Wish::Note => cx.shell.output().append(known(), Tone::Info),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read as _, Write as _},
        net::{Shutdown, TcpStream},
        sync::Arc,
        thread,
        time::Duration,
    };

    use crossbeam_channel::bounded;
    use retrowork_host::{place::Place, work::Works};

    use super::*;

    /// More than a connection keeps for a program that does not take it yet.
    const MANY: usize = 20 * 1024 * 1024;
    const LIMIT: Duration = Duration::from_secs(20);

    /// Lets a port here stand for one that `serve` gets the connections of. Returns the
    /// place there, a connection here, and what keeps the port.
    fn connected(serve: impl Fn(TcpStream) + Send + 'static) -> (Place, TcpStream, impl Sized) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || listener.incoming().flatten().for_each(serve));
        let mut works = Works::default();
        crate::works_there(&mut works);
        let there = Place::this_computer(works);
        let mut works = Works::default();
        works.add::<StandForPort>();
        works.share(Route::Here(there.clone()));
        let here = Place::this_computer(works);
        let (tell, told) = bounded(1);
        let sink = Arc::new(move |event| match event {
            Told::Event(port) => tell.send(port).is_ok(),
            Told::Ended(_) => true,
        });
        let stands = here.start(StandForPort(There::own(port)), sink).unwrap();
        // The other one is taken, so this one has a number of its own.
        let port_here = told.recv_timeout(LIMIT).unwrap();
        assert_ne!(port_here, port);
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port_here)).unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream.set_write_timeout(Some(LIMIT)).unwrap();
        (there, stream, (here, stands))
    }

    #[test]
    fn both_programs_can_send_much_before_they_read() {
        let (_there, mut stream, _stands) = connected(|mut stream| {
            // Sends everything while it reads, as a server with several threads does.
            let mut sends = stream.try_clone().unwrap();
            thread::spawn(move || sends.write_all(&vec![7; MANY]));
            let mut taken = Vec::new();
            stream.read_to_end(&mut taken).unwrap();
            // Answers after the other program has said that it sends nothing more.
            stream.write_all(&taken.len().to_be_bytes()).unwrap();
        });
        stream.write_all(&vec![8; MANY]).unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let mut taken = Vec::new();
        stream.read_to_end(&mut taken).unwrap();
        assert_eq!(taken.len(), MANY + size_of::<usize>());
        let sum = taken.iter().fold(0, |sum, byte| sum + usize::from(*byte));
        let count = MANY.to_be_bytes().map(usize::from).iter().sum::<usize>();
        assert_eq!(sum, 7 * MANY + count);
    }

    #[test]
    fn a_program_that_takes_nothing_does_not_keep_the_window_open() {
        let (keep, kept) = bounded(1);
        let (there, stream, stands) = connected(move |stream| {
            // Neither reads nor ends.
            let _ = keep.send(stream);
        });
        stream
            .set_write_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        while (&stream).write(&[0; 64 * 1024]).is_ok() {}
        let _silent = kept.recv_timeout(LIMIT).unwrap();
        drop(stands);
        assert!(there.close(LIMIT));
    }

    #[test]
    fn a_port_can_be_one_of_a_computer_that_the_other_one_knows() {
        let read = |text: &str| There::read(text).map(|there| there.to_string());
        for (text, expected) in [
            (" 8080 ", Some("8080")),
            ("localhost:80", Some("80")),
            ("db:5432", Some("db:5432")),
            ("0", None),
            ("65536", None),
            ("db", None),
            (":80", None),
            ("two words:80", None),
        ] {
            assert_eq!(read(text).as_deref(), expected, "{text}");
        }
    }

    #[test]
    fn addresses_of_the_other_computer_itself_are_reached_through_a_port_here() {
        let port = |address: &str| port_there(&Url::parse(address).unwrap());
        for (address, expected) in [
            ("http://localhost:8080/a?b", Some(8080)),
            ("http://127.0.0.1:3000", Some(3000)),
            ("http://0.0.0.0:3000/", Some(3000)),
            ("http://[::1]:9000/", Some(9000)),
            ("https://localhost/", Some(443)),
            ("http://app.localhost:1/", Some(1)),
            ("https://example.org/", None),
            ("http://192.168.0.7:8080/", None),
        ] {
            assert_eq!(port(address), expected, "{address}");
        }
        for (address, expected) in [
            ("http://0.0.0.0:3000/a?b#c", "http://localhost:4000/a?b#c"),
            ("http://app.localhost:1/", "http://app.localhost:4000/"),
        ] {
            let there = at_port(&Url::parse(address).unwrap(), 4000).unwrap();
            assert_eq!(there.as_str(), expected);
        }
    }
}
