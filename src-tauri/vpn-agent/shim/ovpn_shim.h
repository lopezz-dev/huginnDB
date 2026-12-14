/* A C ABI over the OpenVPN 3 core client, compiled with
 * OPENVPN_EXTERNAL_TUN_FACTORY so no operating-system tunnel adapter is ever
 * created: IP packets are handed to the embedder (Rust and smoltcp) instead of
 * a network interface. No administrator rights, no change to the machine's
 * routes.
 *
 * Threading: ovpn_shim_connect() blocks and runs the OpenVPN event loop on the
 * calling thread, and every callback fires on that thread. ovpn_shim_send()
 * and ovpn_shim_stop() may be called from any thread. Every other function is
 * called before connect(), on the thread that will call it. */
#ifndef HUGINNDB_OVPN_SHIM_H
#define HUGINNDB_OVPN_SHIM_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct ovpn_shim ovpn_shim;

typedef struct ovpn_callbacks
{
    void *ctx;
    void (*on_log)(void *ctx, const char *text);
    /* A core event (CONNECTING, CONNECTED, RECONNECTING, AUTH_FAILED,
     * DYNAMIC_CHALLENGE, ...). `info` is the event's detail; for
     * DYNAMIC_CHALLENGE it is the cookie to answer with. */
    void (*on_event)(void *ctx, const char *name, const char *info, int error, int fatal);
    /* The tunnel is configured: the IPv4 address the server pushed, its prefix,
     * the MTU, and the IPv4 DNS servers it pushed as a comma-separated list
     * (empty when it pushed none). Fires again after every reconnection. */
    void (*on_tun_up)(void *ctx, const char *ip4, int prefix, int mtu, const char *dns4);
    /* One IP packet that came out of the tunnel, bound for the local stack. */
    void (*on_packet)(void *ctx, const uint8_t *data, size_t len);
} ovpn_callbacks;

/* What the profile asks of the person, read by ovpn_shim_new(). */
typedef struct ovpn_eval
{
    /* Nonzero when the profile needs no username and password. */
    int autologin;
    /* The prompt of a static challenge (usually a one-time code), empty if
     * the profile has none. */
    char static_challenge[512];
    int static_challenge_echo;
    /* Filled when ovpn_shim_new() returns NULL. */
    char error[512];
} ovpn_eval;

/* Parses `config` (the .ovpn text). Returns NULL with `eval->error` filled
 * when the profile cannot be used. */
ovpn_shim *ovpn_shim_new(const char *config, ovpn_callbacks callbacks, ovpn_eval *eval);

/* Credentials for the next connect(). Any argument may be NULL.
 * `dynamic_cookie` is the DYNAMIC_CHALLENGE event's info, when answering one.
 * Returns 0, or -1 with `err` filled. */
int ovpn_shim_provide_creds(ovpn_shim *shim,
                            const char *username,
                            const char *password,
                            const char *response,
                            const char *dynamic_cookie,
                            char *err,
                            size_t err_len);

/* Splits a dynamic challenge cookie into the prompt to show. Returns 0, or -1
 * if `cookie` is not one. */
int ovpn_shim_parse_dynamic_challenge(const char *cookie,
                                      char *challenge,
                                      size_t challenge_len,
                                      int *echo,
                                      int *response_required);

/* Blocks until the session ends. Returns 0 on a clean stop, -1 with `err`
 * filled otherwise. */
int ovpn_shim_connect(ovpn_shim *shim, char *err, size_t err_len);

/* Queues one IP packet from the local stack into the tunnel. Thread-safe.
 * Returns 0 if queued, -1 if the tunnel is not up. */
int ovpn_shim_send(ovpn_shim *shim, const uint8_t *data, size_t len);

/* Asks a running connect() to return. Thread-safe. */
void ovpn_shim_stop(ovpn_shim *shim);

void ovpn_shim_free(ovpn_shim *shim);

#ifdef __cplusplus
}
#endif

#endif
