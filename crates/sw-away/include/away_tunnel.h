// The tunnel to a home server, for the apps. Written by hand to match crates/sw-away/src/lib.rs.
#ifndef AWAY_TUNNEL_H
#define AWAY_TUNNEL_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#pragma clang assume_nonnull begin

/// An open tunnel, with the proxy on this device that leads into it.
typedef struct AwayTunnel AwayTunnel;

/// How things stand with the tunnel.
typedef enum __attribute__((enum_extensibility(open))) AwayPhase : uint8_t {
    /// Not connected yet, or not any more. It goes on trying by itself.
    AwayPhaseConnecting = 0,
    /// The server is there.
    AwayPhaseConnected = 1,
    /// The server doesn't know this device's key. It tries no more.
    AwayPhaseUnknownKey = 2,
    /// Watching from away was turned off on the server. It tries no more.
    AwayPhaseOff = 3,
    /// The relay turned this device's pass away.
    AwayPhasePassRefused = 4,
    /// The tunnel couldn't start on this device. It tries no more.
    AwayPhaseFailed = 5,
} AwayPhase;

typedef struct AwayState {
    AwayPhase phase;
    /// What this device sends goes through the relay, as far as it knows.
    bool relayed;
} AwayState;

typedef struct AwayRelay {
    /// `https://…`
    const char *url;
    uint16_t discovery_port;
} AwayRelay;

typedef struct AwaySetup {
    /// This device's private key and the server's public one, 32 bytes each.
    const uint8_t *secret;
    const uint8_t *server;
    /// The relay pass for this device's key.
    const char *pass;
    const AwayRelay *relays;
    size_t relay_count;
    /// The proxy lets in whoever knows this name and password (HTTP Basic). Neither may hold a colon.
    const char *user;
    const char *password;
    /// For tests: the one certificate (DER) a relay may have, or NULL for the authorities browsers trust.
    const uint8_t *_Nullable relay_certificate;
    size_t relay_certificate_length;
    /// For tests: never look for a direct path.
    bool relay_only;
} AwaySetup;

/// Called on a thread of the tunnel's own, at every change. It must not call back into the tunnel.
typedef void (*AwayChanged)(void *_Nullable context, AwayState state);

/// Opens the proxy at once and the tunnel behind it on a thread of its own. NULL if the setup can't be used. Everything
/// the setup points to is copied.
AwayTunnel *_Nullable away_open(const AwaySetup *setup, AwayChanged changed, void *_Nullable context);

/// The proxy's port on 127.0.0.1.
uint16_t away_port(const AwayTunnel *tunnel);

/// This device moved to another network.
void away_network_changed(const AwayTunnel *tunnel);

/// Closes the proxy and the tunnel and frees `tunnel`. Returns at once; the goodbye to the server takes up to 0.3 s more.
/// `changed` is not called any more once this has returned.
void away_close(AwayTunnel *tunnel);

#pragma clang assume_nonnull end

#endif
