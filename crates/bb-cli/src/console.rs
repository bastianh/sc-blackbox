//! Commands for `bb play`, typed on stdin or scheduled with `--at`.

use bb_replay::{parse_ms, ActionMode, ActionStatus, Fault};

pub const HELP: &str = "\
Commands (type one and press Enter):
  disconnect           drop every connection, like a game crash
  outage <time>        drop connections and refuse new ones for <time>, like a restart
  end                  end every stream normally
  stall <time>         send nothing for <time>
  corrupt              send each client one frame that doesn't decode
  regen <passphrase>   new passphrase: streams end with UNAUTHENTICATED
  lockout              RESOURCE_EXHAUSTED for a second
  kick <client>        drop one client (see `clients`)
  drop <percent>       lose this share of frames from now on (0 to stop)
  jitter <ms>          hold frames back by up to <ms> (0 to stop)
  nopass on|off        answer every call with UNAVAILABLE
  actions accept|game|<status>   how TriggerGameAction is answered
  play | pause | seek <time>
  clients | help
Times: 2000, 2000ms, 2s.";

#[derive(Clone, Debug, PartialEq)]
pub enum Console {
    Fault(Fault),
    Drop(f64),
    Jitter(u32),
    NoPassphrase(bool),
    Actions(ActionMode),
    Play,
    Pause,
    Seek { t_us: u64 },
    Clients,
    Help,
}

impl Console {
    pub fn parse(line: &str) -> Result<Self, String> {
        let mut words = line.split_whitespace();
        let name = words.next().unwrap_or_default();
        let arg = words.next();
        Ok(match name {
            "drop" => Self::Drop(
                arg.and_then(|a| a.trim_end_matches('%').parse().ok())
                    .filter(|p: &f64| (0.0..=100.0).contains(p))
                    .ok_or("drop needs a percentage from 0 to 100")?,
            ),
            "jitter" => Self::Jitter(
                arg.and_then(parse_ms)
                    .and_then(|ms| u32::try_from(ms).ok())
                    .ok_or("jitter needs milliseconds")?,
            ),
            "nopass" => Self::NoPassphrase(match arg {
                Some("on") => true,
                Some("off") => false,
                _ => return Err("nopass on or nopass off".into()),
            }),
            "actions" => Self::Actions(parse_action_mode(arg.unwrap_or_default())?),
            "play" => Self::Play,
            "pause" => Self::Pause,
            "seek" => Self::Seek {
                t_us: arg.and_then(parse_ms).ok_or("seek needs a time")? * 1000,
            },
            "clients" => Self::Clients,
            "help" | "?" => Self::Help,
            _ => Self::Fault(Fault::parse(line)?),
        })
    }
}

/// `accept`, `game`, or a status such as `rate-limited`.
pub fn parse_action_mode(text: &str) -> Result<ActionMode, String> {
    match text {
        "accept" => Ok(ActionMode::Accept),
        "game" => Ok(ActionMode::GameLike),
        other => ActionStatus::parse(other).map(ActionMode::Always).ok_or_else(|| {
            let statuses: Vec<_> = ActionStatus::ALL.iter().map(|s| s.name()).collect();
            format!("actions is accept, game or one of {}", statuses.join(", "))
        }),
    }
}

/// `--at 10s=stall 2s`: a command at a recording time.
#[derive(Clone, Debug, PartialEq)]
pub struct Scheduled {
    pub t_us: u64,
    pub command: Console,
    pub done: bool,
}

impl Scheduled {
    pub fn parse(text: &str) -> Result<Self, String> {
        let (time, command) = text
            .split_once('=')
            .ok_or_else(|| format!("--at {text:?}: write <time>=<command>, such as 10s=disconnect"))?;
        Ok(Self {
            t_us: parse_ms(time.trim()).ok_or_else(|| format!("--at: can't read the time {time:?}"))?
                * 1000,
            command: Console::parse(command.trim())?,
            done: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands() {
        assert_eq!(Console::parse("drop 12.5"), Ok(Console::Drop(12.5)));
        assert_eq!(Console::parse("jitter 2s"), Ok(Console::Jitter(2000)));
        assert_eq!(Console::parse("seek 1.5s"), Ok(Console::Seek { t_us: 1_500_000 }));
        assert_eq!(
            Console::parse("actions rate-limited"),
            Ok(Console::Actions(ActionMode::Always(ActionStatus::RateLimited)))
        );
        assert_eq!(Console::parse("disconnect"), Ok(Console::Fault(Fault::Disconnect)));
        assert!(Console::parse("drop 150").is_err());
        assert!(Console::parse("actions maybe").is_err());
    }

    #[test]
    fn parses_scheduled_commands() {
        let s = Scheduled::parse("10s=stall 2s").unwrap();
        assert_eq!(s.t_us, 10_000_000);
        assert_eq!(s.command, Console::Fault(Fault::Stall { ms: 2000 }));
        assert!(Scheduled::parse("disconnect").is_err());
    }
}
