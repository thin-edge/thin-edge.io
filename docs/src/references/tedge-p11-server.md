---
title: tedge-p11-server
tags: [Reference, Security, "PKCS #11", CLI]
description: "An optional component for accessing PKCS #11 cryptographic tokens"
---

## Description

**tedge-p11-server** is an optional component used by %%te%% for accessing PKCS #11 cryptographic
tokens. It should be used when it's not possible to load the PKCS #11 dynamic module in `tedge`
directly at runtime, e.g. when running a statically linked %%te%% on musl or when `tedge` doesn't
have the permission to view/access cryptographic tokens, e.g. because it runs in a container.

If you can load dynamic objects at runtime and can access the token directly, `tedge-p11-server` can
be used, but you can also use the `module` cryptoki mode, where the module is used directly in
tedge. [See guide](./hsm-support.md#step-2-tedge-setup).


## Connecting to the server from tedge

`tedge-p11-server` exposes a UNIX socket `tedge` will connect to to verify the client certificate
when connecting to the cloud. To make `tedge` use `tedge-p11-server` for client authentication, it's
necessary to set the mode to `socket`:

```shell
tedge config set device.cryptoki.mode socket
tedge config set device.cryptoki.socket_path /path/to/socket.sock # default: /run/tedge-p11-server/tedge-p11-server.sock
```

## Running the server

After installing `tedge-p11-server` package, the `tedge-p11-server.socket` unit will be started,
which creates a socket that will activate `tedge-p11-server.service` once `tedge` attempts to
connect to it. To ensure it will be triggered, you can run the following:

```sh
systemctl status tedge-p11-server.service
```

```sh title="systemctl status tedge-p11-server.service"
○ tedge-p11-server.service - tedge-p11-server
     Loaded: loaded (/etc/systemd/system/tedge-p11-server.service; disabled; preset: enabled)
     Active: inactive (dead)
TriggeredBy: ● tedge-p11-server.socket
```

For more information about socket activation, see [systemd.socket(5)][1].

[1]: https://www.freedesktop.org/software/systemd/man/latest/systemd.socket.html

### Invoking the server from the CLI

Alternatively, you can start the server manually from the CLI:

```shell
tedge-p11-server --module-path /path/to/pkcs11-module.so
```
```sh title="Output"
2025-05-06T11:13:40.171073Z  INFO tedge_p11_server: Using cryptoki configuration cryptoki_config=CryptokiConfigDirect { module_path: "/path/to/pkcs11-module.so", pin: "[REDACTED]", uri: None }
2025-05-06T11:12:21.748700Z  INFO tedge_p11_server: Server listening listener=Some("./tedge-p11-server.sock")
```

`tedge-p11-server` will create the socket and delete it when it exits.

### Configuring tedge

After ensuring `tedge` will be able to connect to the socket mounting it to an accessible path and setting up appropriate permissions (connecting clients need to have read/write permissions) set the following `tedge` options:

```sh
tedge config set device.cryptoki.enable socket
tedge config set device.cryptoki.socket_path /path/to/socket.sock
tedge config set device.cryptoki.pin 123456
tedge config set device.cryptoki.uri "pkcs11:model=SoftHSM%20v2;manufacturer=SoftHSM%20project;serial=83f9cf49039c051a;token=my-token"
tedge config set device.key_uri "pkcs11:model=SoftHSM%20v2;manufacturer=SoftHSM%20project;serial=83f9cf49039c051a;token=my-token;id=%01;object=my-key;type=private"
```

## Key selection

In addition to the key selection behaviour described on [main HSM reference page](./hsm-support.md#key-selection),
the `device.cryptoki.uri` option of `tedge-p11-server` limits the tokens and keys `tedge` can use:

- For signing, the attributes of `device.cryptoki.uri` take precedence over those of `device.key_uri`.
  For example, if `device.cryptoki.uri` identifies a token,
  then regardless of the value of `device.key_uri`,
  only objects from this token are considered for a key.
- `tedge cert create-csr` and the `tedge hsm` commands `init`, `create-key`, `delete-key` and `change-pin`
  fail if the requested URI sets another value for an attribute of `device.cryptoki.uri`.
- If `device.cryptoki.uri` identifies a key, only that key can be used.
  Commands using another key or the whole token fail,
  including `tedge hsm change-pin` and `tedge cert create-csr` without `device.key_uri`.
  To use these commands, set `device.cryptoki.uri` to a URI of the token
  and select the key with `device.key_uri`.
- `tedge hsm list-tokens`, and `tedge hsm list-keys` with a URI, are not limited by `device.cryptoki.uri`.
  `tedge hsm list-keys` without a URI only lists the keys matching `device.cryptoki.uri`.

## Relevant configuration

```text command="tedge config list --doc device.cryptoki" title="tedge config list --doc device.cryptoki"
       device.cryptoki.mode  Whether to use a Hardware Security Module for authenticating the MQTT connection with the cloud.  "off" to not use the HSM, "module" to use the provided cryptoki dynamic module, "socket" to access the HSM via tedge-p11-server signing service.
                             Examples: off, module, socket

device.cryptoki.module_path  A path to the PKCS#11 module used for interaction with the HSM.  Needs to be set when `device.cryptoki.mode` is set to `module`.
                             Example: /usr/lib/x86_64-linux-gnu/opensc-pkcs11.so

        device.cryptoki.pin  Pin value for logging into the HSM.
                             Example: 123456

        device.cryptoki.uri  A PKCS #11 URI limiting the tokens and keys that tedge-p11-server can use.  The `tedge hsm` init, create-key, delete-key and change-pin commands, and reading the public key (e.g. by `tedge cert create-csr`), can only use the token or key selected by this URI. Attributes missing from the requested URI are taken from this URI, and a request setting another value for an attribute fails. If this URI selects a key (has `object` or `id` attributes), only that key can be used, so commands using other keys or the whole token (like change-pin) fail; to use them, set this to a URI of the token. If unset, these commands can be used with all tokens.  For signing, the attributes of this URI take precedence over those of `device.key_uri`. For example, if `cryptoki.uri=pkcs11:token=token1` and `device.key_uri=pkcs11:token=token2;object=key1`, tedge-p11-server uses the URI `pkcs11:token=token1;object=key1`.  The `tedge hsm` list-tokens command, and list-keys with a URI, are unaffected by this option. list-keys without a URI lists the keys matching this URI.  For more information about PKCS11 URIs, see RFC7512.
                             Example: pkcs11:token=my-pkcs11-token;object=my-key

device.cryptoki.socket_path  A path to the tedge-p11-server socket.  Needs to be set when `device.cryptoki.mode` is set to `socket`.
                             Example: /run/tedge-p11-server/tedge-p11-server.sock
```

## Version compatibility with tedge

Starting from version `2.0.0`, we commit to full backwards compatibility for `tedge` with respect to `tedge-p11-server`.
`tedge 2.0.0` is compatible with `tedge-p11-server≥1.7.0` and any new `tedge` version will keep supporting
that `tedge-p11-server` version, so you will be able to update main `tedge` without also having to update
`tedge-p11-server`, if you aren't using any new `tedge-p11-server` features.

However before `tedge 2.0.0`, some versions of `tedge` and `tedge-p11-server` may be incompatible with each other,
because of breaking changes being made to the message format introduced in these versions. See table below:

| Range of mutually compatible `tedge-p11-server` and `tedge` versions | commit | Protocol compatibility break |
| --- | --- | --- |
| `≥1.7.0` | `2c7d88a391` | Added `GetPublicKeyPem*`, `CreateKey*`, `GetTokensUris*` frames and optional `pin` fields. |
| `1.6.1` | `72c9b88ebe` | Added `SignRequestWithSigScheme` support for signature scheme selection. |
| `1.5.0 - 1.6.0`  | - | Initial version |

## Command help

<!-- the command component doesn't generate any output, perhaps because tedge-p11-server binary isn't present? -->
```text command="tedge-p11-server --help" title="tedge-p11-server --help"
thin-edge.io service for passing PKCS#11 cryptographic tokens

Usage: tedge-p11-server [OPTIONS]

Options:
      --socket-path <SOCKET_PATH>
          A path where the UNIX socket listener will be created
          
          [env: TEDGE_DEVICE_CRYPTOKI_SOCKET_PATH]

      --module-path <MODULE_PATH>
          The path to the PKCS#11 module
          
          [env: TEDGE_DEVICE_CRYPTOKI_MODULE_PATH]

      --pin <PIN>
          The PIN for the PKCS#11 token
          
          [env: TEDGE_DEVICE_CRYPTOKI_PIN]

      --uri <URI>
          A URI limiting the tokens and keys that clients can use.
          
          Management requests (init, create/delete key, change PIN) and reading public keys can only use the token or key selected by this URI. If the URI selects a key, only that key can be used. For signing, the attributes of this URI take precedence over the requested ones. Listing tokens, and listing keys of an explicitly requested token, is not limited.
          
          See RFC #7512.
          
          [env: TEDGE_DEVICE_CRYPTOKI_URI]

      --log-level <LOG_LEVEL>
          Configures the logging level.
          
          One of error/warn/info/debug/trace. Logs with verbosity lower or equal to the selected level will be printed, i.e. warn prints ERROR and WARN logs and trace prints logs of all levels.

      --config-dir <CONFIG_DIR>
          [env: TEDGE_CONFIG_DIR, default: /etc/tedge]

  -h, --help
          Print help (see a summary with '-h')

  -V, --version
          Print version
```
