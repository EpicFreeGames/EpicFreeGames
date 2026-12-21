use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(name = "epicfreegames")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    Run {
        #[arg(long, value_delimiter = ',')]
        roles: Vec<Role>,
    },
    Migrate,
    RegisterCommands,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Role {
    Web,
    DiscordHandler,
    WebhookSender,
}

impl Role {
    pub const ALL: [Self; 3] = [Self::Web, Self::DiscordHandler, Self::WebhookSender];
}

pub fn resolve_roles(cli_roles: &[Role]) -> Result<Vec<Role>, String> {
    if !cli_roles.is_empty() {
        return Ok(cli_roles.to_vec());
    }
    let Some(value) = std::env::var_os("EPICFREEGAMES_ROLES") else {
        return Ok(Role::ALL.to_vec());
    };
    let value = value
        .into_string()
        .map_err(|_| "EPICFREEGAMES_ROLES must be valid Unicode".to_owned())?;
    parse_roles(&value)
}

fn parse_roles(value: &str) -> Result<Vec<Role>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(Role::ALL.to_vec());
    }
    trimmed
        .split(',')
        .map(|role| {
            let role = role.trim();
            Role::from_str(role, false).map_err(|_| format!("unknown role: {role}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::{Cli, Command, Role, parse_roles};

    #[test]
    fn parses_comma_separated_roles() {
        let cli = Cli::try_parse_from([
            "epicfreegames",
            "run",
            "--roles",
            "web,discord-handler,webhook-sender",
        ])
        .unwrap();

        let Some(Command::Run { roles }) = cli.command else {
            panic!("expected run command");
        };
        assert_eq!(
            roles,
            [Role::Web, Role::DiscordHandler, Role::WebhookSender]
        );
    }

    #[test]
    fn parses_env_roles_with_whitespace_and_empty_default() {
        assert_eq!(parse_roles("").unwrap(), Role::ALL);
        assert_eq!(parse_roles("   ").unwrap(), Role::ALL);
        assert_eq!(
            parse_roles(" web , webhook-sender ").unwrap(),
            [Role::Web, Role::WebhookSender]
        );
        assert!(parse_roles("web,,webhook-sender").is_err());
        assert!(parse_roles("bogus").is_err());
    }
}
