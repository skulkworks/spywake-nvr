use clap::{Subcommand, ValueEnum};
use std::{io::Write, path::Path};
use sw_serve::{PushDelivery, PushEnvironment, PushOutcome, send_push};

#[derive(Subcommand)]
pub(crate) enum PushCmd {
    /// Send a signed generic notification to one device.
    Test {
        /// Hex APNs token from the device.
        #[arg(long)]
        token: String,
        /// APNs environment matching the app's entitlement.
        #[arg(long, value_enum)]
        environment: Environment,
        /// App bundle identifier.
        #[arg(long, default_value = "com.spywake.app")]
        topic: String,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Environment {
    Development,
    Production,
}

impl PushCmd {
    pub(crate) async fn run(self, data: &Path, out: impl Write) -> anyhow::Result<()> {
        let Self::Test {
            token,
            environment,
            topic,
        } = self;
        let id = uuid::Uuid::new_v4();
        let delivery = PushDelivery {
            id,
            expires_at: jiff::Timestamp::now().as_second() + 60,
            environment: match environment {
                Environment::Development => PushEnvironment::Development,
                Environment::Production => PushEnvironment::Production,
            },
            topic: &topic,
            token: &token,
            blob: id.as_bytes(),
            test: true,
        };
        print_outcome(out, send_push(data, &delivery).await?)?;
        Ok(())
    }
}

fn print_outcome(mut out: impl Write, outcome: PushOutcome) -> std::io::Result<()> {
    match outcome {
        PushOutcome::Accepted => writeln!(out, "accepted"),
        PushOutcome::InvalidToken {
            invalidated_at_ms: Some(timestamp),
        } => writeln!(out, "invalid_token (invalidated_at_ms={timestamp})"),
        PushOutcome::InvalidToken {
            invalidated_at_ms: None,
        } => writeln!(out, "invalid_token"),
        PushOutcome::RateLimited { retry_after } => {
            writeln!(out, "rate_limited (retry_after={retry_after}s)")
        }
        PushOutcome::TransientFailure { .. } => writeln!(out, "transient_failure"),
        PushOutcome::NeedsPlus => writeln!(out, "needs_plus"),
        PushOutcome::ConfigurationFailure => writeln!(out, "configuration_failure"),
    }
}
