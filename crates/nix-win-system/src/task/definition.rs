use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

const SOURCE: &str = "nix-win";

// The day every schedule counts from. Any past day does; a fixed one keeps the task the same.
const FIRST_DAY: &str = "2026-01-01";

/// A program that Windows starts for the user who runs nix-win.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskDefinition {
    pub program: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub run_level: RunLevel,
    pub triggers: Vec<Trigger>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunLevel {
    /// The user's normal rights.
    #[default]
    User,
    /// The user's highest rights: administrator, without a prompt.
    Highest,
}

/// When a task starts. Times are local, as `HH:MM`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Trigger {
    /// When the user signs in.
    Logon,
    Daily {
        at: String,
    },
    Weekly {
        at: String,
        days: Vec<Day>,
    },
    /// Every so many minutes, around the clock.
    Every {
        minutes: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Day {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

const DAYS: [Day; 7] = [
    Day::Monday,
    Day::Tuesday,
    Day::Wednesday,
    Day::Thursday,
    Day::Friday,
    Day::Saturday,
    Day::Sunday,
];

fn check_time(at: &str) -> Result<()> {
    let number = |text: &str| text.parse::<u32>().unwrap_or(u32::MAX);
    let digits = |c: (usize, char)| c.0 == 2 || c.1.is_ascii_digit();
    let shaped = at.len() == 5 && at.char_indices().all(digits) && at.as_bytes()[2] == b':';
    if !shaped || number(&at[..2]) > 23 || number(&at[3..]) > 59 {
        bail!("not a time as HH:MM: {at:?}");
    }
    Ok(())
}

impl Trigger {
    fn validate(&self) -> Result<()> {
        match self {
            Trigger::Logon => Ok(()),
            Trigger::Daily { at } => check_time(at),
            Trigger::Weekly { at, days } => {
                if days.is_empty() || !days.is_sorted_by(|a, b| a < b) {
                    bail!("name each day of the week once, from Monday on");
                }
                check_time(at)
            }
            // Windows repeats at most every 31 days.
            Trigger::Every { minutes } if (1..=44_640).contains(minutes) => Ok(()),
            Trigger::Every { minutes } => bail!("a task can't start every {minutes} minutes"),
        }
    }

    fn to_xml(&self, user: &str) -> String {
        let start = |at: &str| format!("<StartBoundary>{FIRST_DAY}T{at}:00</StartBoundary>");
        match self {
            Trigger::Logon => {
                format!("<LogonTrigger><UserId>{user}</UserId></LogonTrigger>")
            }
            Trigger::Daily { at } => format!(
                "<CalendarTrigger>{}<ScheduleByDay><DaysInterval>1</DaysInterval></ScheduleByDay>\
                 </CalendarTrigger>",
                start(at)
            ),
            Trigger::Weekly { at, days } => {
                let days: String = days.iter().map(|day| format!("<{day:?} />")).collect();
                format!(
                    "<CalendarTrigger>{}<ScheduleByWeek><DaysOfWeek>{days}</DaysOfWeek>\
                     <WeeksInterval>1</WeeksInterval></ScheduleByWeek></CalendarTrigger>",
                    start(at)
                )
            }
            Trigger::Every { minutes } => format!(
                "<TimeTrigger><Repetition><Interval>PT{minutes}M</Interval></Repetition>{}\
                 </TimeTrigger>",
                start("00:00")
            ),
        }
    }

    fn from_xml(kind: &str, xml: &str) -> Option<Trigger> {
        // Something this type can't say, set by hand in the Task Scheduler.
        let foreign = ["EndBoundary", "Delay", "RandomDelay", "ExecutionTimeLimit"];
        if foreign.iter().any(|tag| element(xml, tag).is_some())
            || element(xml, "Enabled") == Some("false")
        {
            return None;
        }
        let at = || {
            let time = element(xml, "StartBoundary")?.split_once('T')?.1;
            time.get(..5).map(str::to_string)
        };
        match kind {
            "LogonTrigger" => Some(Trigger::Logon),
            "TimeTrigger" => {
                let interval = element(element(xml, "Repetition")?, "Interval")?;
                minutes(interval).map(|minutes| Trigger::Every { minutes })
            }
            "CalendarTrigger" => match element(xml, "ScheduleByWeek") {
                Some(week) => Some(Trigger::Weekly {
                    at: at()?,
                    days: DAYS
                        .into_iter()
                        .filter(|day| week.contains(&format!("<{day:?}")))
                        .collect(),
                }),
                None => (element(xml, "DaysInterval") == Some("1"))
                    .then(at)?
                    .map(|at| Trigger::Daily { at }),
            },
            _ => None,
        }
    }
}

// Windows writes the `PT90M` of a task back as `PT1H30M`.
fn minutes(duration: &str) -> Option<u32> {
    let (mut total, mut number) = (0, 0);
    for c in duration.strip_prefix('P')?.chars() {
        match c {
            '0'..='9' => number = number * 10 + c.to_digit(10)?,
            'D' => total += std::mem::take(&mut number) * 24 * 60,
            'H' => total += std::mem::take(&mut number) * 60,
            'M' => total += std::mem::take(&mut number),
            'T' => {}
            _ => return None,
        }
    }
    Some(total)
}

// No XML parser: it reads only the tasks that `TaskDefinition::to_xml` wrote.
fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let start = xml.find(&format!("<{name}>"))? + name.len() + 2;
    let length = xml[start..].find(&format!("</{name}>"))?;
    Some(&xml[start..start + length])
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

pub fn is_ours(xml: &str) -> bool {
    element(xml, "RegistrationInfo").and_then(|info| element(info, "Source")) == Some(SOURCE)
}

/// The task without its on or off, which the Task Scheduler writes there when someone turns it.
pub fn without_enabled(xml: &str) -> String {
    let without = || {
        let settings = element(xml, "Settings")?;
        let start = settings.find("<Enabled>")?;
        let (before, on) = settings.split_at(start);
        let after = on.split_once("</Enabled>")?.1;
        Some(xml.replacen(settings, &(before.trim_end().to_string() + after), 1))
    };
    without().unwrap_or_else(|| xml.to_string())
}

// The path of each element, such as `Task/Actions/Exec`. `None` for text that is no whole XML.
fn element_paths(xml: &str) -> Option<Vec<String>> {
    let (mut open, mut found): (Vec<&str>, Vec<String>) = (Vec::new(), Vec::new());
    let mut rest = xml.trim();
    while !rest.is_empty() {
        let start = rest.find('<')?;
        let outside = open.is_empty() && !rest[..start].trim().is_empty();
        let tag = &rest[start + 1..];
        let end = if tag.starts_with("!--") { "-->" } else { ">" };
        let length = tag.find(end)?;
        rest = &tag[length + end.len()..];
        let tag = &tag[..length];
        if outside {
            return None;
        } else if tag.starts_with(['?', '!']) {
            continue;
        } else if let Some(name) = tag.strip_prefix('/') {
            if open.pop()? != name.trim_end() {
                return None;
            }
            continue;
        }
        if open.is_empty() && !found.is_empty() {
            return None;
        }
        let name = tag.trim_end_matches('/').split_whitespace().next()?;
        open.push(name);
        found.push(open.join("/"));
        if tag.ends_with('/') {
            open.pop();
        }
    }
    open.is_empty().then_some(found)
}

/// Whether the XML is a whole task of ours, that the Task Scheduler can make again.
pub fn is_complete(xml: &str) -> bool {
    let Some(paths) = element_paths(xml) else {
        return false;
    };
    let has = |path: &str| paths.iter().any(|found| found == path);
    let program = element(xml, "Exec").and_then(|exec| element(exec, "Command"));
    // Someone may have given a task of ours another action than a program.
    let others = ["ComHandler", "SendEmail", "ShowMessage"];
    let acts = has("Task/Actions/Exec/Command")
        && program.is_some_and(|program| !program.trim().is_empty())
        || others
            .iter()
            .any(|kind| has(&format!("Task/Actions/{kind}")));
    let parts = [
        "RegistrationInfo/Source",
        "Triggers",
        "Principals",
        "Settings",
    ];
    is_ours(xml) && acts && parts.iter().all(|part| has(&format!("Task/{part}")))
}

impl TaskDefinition {
    pub fn validate(&self) -> Result<()> {
        if self.program.trim().is_empty() {
            bail!("it has no program");
        }
        let texts = [
            Some(&self.program),
            self.arguments.as_ref(),
            self.working_directory.as_ref(),
            self.description.as_ref(),
        ];
        if texts
            .into_iter()
            .flatten()
            .any(|text| text.contains(char::is_control) || text.trim() != text)
        {
            bail!("a text of it holds a control character, or a space at an end");
        }
        if [&self.arguments, &self.working_directory, &self.description]
            .iter()
            .any(|text| text.as_deref() == Some(""))
        {
            bail!("leave out a text instead of making it empty");
        }
        if self.triggers.is_empty() {
            bail!("it has no trigger, so it would never start");
        }
        self.triggers.iter().try_for_each(Trigger::validate)
    }

    pub fn to_xml(&self, user: &str) -> String {
        let optional = |name: &str, text: &Option<String>| match text {
            Some(text) => format!("<{name}>{}</{name}>", escape(text)),
            None => String::new(),
        };
        let triggers: String = self.triggers.iter().map(|t| t.to_xml(user)).collect();
        let level = match self.run_level {
            RunLevel::User => "LeastPrivilege",
            RunLevel::Highest => "HighestAvailable",
        };
        format!(
            "<Task version=\"1.4\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\
             <RegistrationInfo><Source>{SOURCE}</Source>{}</RegistrationInfo>\
             <Triggers>{triggers}</Triggers>\
             <Principals><Principal id=\"Author\"><UserId>{user}</UserId>\
             <LogonType>InteractiveToken</LogonType><RunLevel>{level}</RunLevel></Principal>\
             </Principals>\
             <Settings><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\
             <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\
             <StartWhenAvailable>true</StartWhenAvailable></Settings>\
             <Actions Context=\"Author\"><Exec><Command>{}</Command>{}{}</Exec></Actions></Task>",
            optional("Description", &self.description),
            escape(&self.program),
            optional("Arguments", &self.arguments),
            optional("WorkingDirectory", &self.working_directory),
        )
    }

    /// What it runs, in one line.
    pub fn command(&self) -> String {
        let arguments = self.arguments.iter().map(|text| format!(" {text}"));
        format!("{}{}", self.program, arguments.collect::<String>())
    }

    /// The definition in a task that nix-win made, or `None` when it was changed to something else.
    pub fn from_xml(xml: &str) -> Option<Self> {
        let text = |xml: &str, name: &str| element(xml, name).map(unescape);
        let exec = element(xml, "Exec")?;
        let mut triggers = Vec::new();
        let mut rest = element(xml, "Triggers")?.trim_start();
        while !rest.is_empty() {
            let kind = &rest[1..rest.find('>')?];
            let end = format!("</{kind}>");
            let length = rest.find(&end)?;
            triggers.push(Trigger::from_xml(kind, &rest[..length])?);
            rest = rest[length + end.len()..].trim_start();
        }
        Some(Self {
            program: text(exec, "Command")?,
            arguments: text(exec, "Arguments"),
            working_directory: text(exec, "WorkingDirectory"),
            description: text(element(xml, "RegistrationInfo")?, "Description"),
            run_level: match element(xml, "RunLevel") {
                Some("HighestAvailable") => RunLevel::Highest,
                _ => RunLevel::User,
            },
            triggers,
        })
    }
}
