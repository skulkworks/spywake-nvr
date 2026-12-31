use anyhow::{Context, Result, ensure};
use std::net::SocketAddr;

pub(crate) fn parse_listen(value: &str) -> Result<SocketAddr> {
    let address: SocketAddr = value
        .parse()
        .context("ListenAddress must be an IP address with a port from 1 to 65535")?;
    ensure!(
        address.port() != 0,
        "ListenAddress must use a port from 1 to 65535"
    );
    Ok(address)
}

pub(crate) fn resolve(
    listen: Option<SocketAddr>,
    origin: Option<String>,
    mut read: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<(Option<SocketAddr>, Option<String>)> {
    let listen = match listen {
        Some(address) => Some(address),
        None => read("ListenAddress")?
            .as_deref()
            .map(parse_listen)
            .transpose()?,
    };
    let origin = match origin {
        Some(value) => Some(value),
        None => read("Origin")?,
    };
    // With no override the server configuration only permits a loopback listener.
    let address = listen.unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));
    let url = sw_serve::https_origin(address, origin.as_deref())
        .context("Origin must be an exact HTTPS address and is required for a wildcard listener")?;
    ensure!(
        origin.is_none() || url.port() != Some(0),
        "Origin must use a port from 1 to 65535"
    );
    Ok((listen, origin))
}

#[cfg(target_os = "macos")]
pub(crate) fn validate(listen: &str, origin: &str) -> Result<()> {
    resolve(None, None, |key| {
        let value = if key == "ListenAddress" {
            listen
        } else {
            origin
        };
        Ok((!value.is_empty()).then(|| value.to_owned()))
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_select_the_fixture_listener_and_origin() {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        assert_ne!(address.port(), 8765);
        let expected_origin = format!("https://{address}");
        let (listen, origin) = resolve(None, None, |key| {
            Ok(match key {
                "ListenAddress" => Some(address.to_string()),
                "Origin" => Some(expected_origin.clone()),
                _ => panic!("unexpected defaults key {key}"),
            })
        })
        .unwrap();
        assert_eq!(listen, Some(address));
        assert_eq!(origin.as_deref(), Some(expected_origin.as_str()));
    }

    #[test]
    fn explicit_flags_override_only_their_own_key() {
        let listen = "127.0.0.1:0".parse().unwrap();
        let origin = "https://example.test:1234";
        assert_eq!(
            resolve(Some(listen), Some(origin.into()), |_| panic!(
                "read an overridden key"
            ))
            .unwrap(),
            (Some(listen), Some(origin.into()))
        );
        assert_eq!(
            resolve(Some(listen), None, |key| {
                assert_eq!(key, "Origin");
                Ok(Some(origin.into()))
            })
            .unwrap(),
            (Some(listen), Some(origin.into()))
        );
        assert_eq!(
            resolve(None, Some(origin.into()), |key| {
                assert_eq!(key, "ListenAddress");
                Ok(Some("[::]:1234".into()))
            })
            .unwrap(),
            (Some("[::]:1234".parse().unwrap()), Some(origin.into()))
        );
    }

    #[test]
    fn missing_defaults_keep_server_configuration() {
        assert_eq!(resolve(None, None, |_| Ok(None)).unwrap(), (None, None));
    }

    #[test]
    fn invalid_defaults_explain_which_setting_to_fix() {
        for (listen, origin, message) in [
            ("localhost:1234", None, "ListenAddress"),
            ("127.0.0.1:0", None, "ListenAddress"),
            ("127.0.0.1:65536", None, "ListenAddress"),
            ("0.0.0.0:1234", None, "Origin"),
            ("[::]:1234", None, "Origin"),
            ("127.0.0.1:1234", Some("http://localhost:1234"), "Origin"),
            ("127.0.0.1:1234", Some("https://localhost:0"), "Origin"),
            ("127.0.0.1:1234", Some("https://localhost:65536"), "Origin"),
            ("127.0.0.1:1234", Some("https://localhost:1234/"), "Origin"),
        ] {
            let error = resolve(None, None, |key| {
                Ok(match key {
                    "ListenAddress" => Some(listen.into()),
                    "Origin" => origin.map(str::to_owned),
                    _ => panic!("unexpected defaults key {key}"),
                })
            })
            .unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }
}
