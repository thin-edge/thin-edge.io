---
title: Connecting to Cumulocity
tags: [Getting Started, Cumulocity, Connection]
sidebar_position: 2
description: Connect %%te%% to Cumulocity and publish telemetry data
---

import UserContext from '@site/src/components/UserContext';
import UserContextForm from '@site/src/components/UserContextForm';

:::tip
#### User Context {#user-context}

You can customize the documentation and commands shown on this page by providing relevant settings which will be reflected in the instructions. It makes it even easier to explore and use %%te%%.

<UserContextForm settings="DEVICE_ID,C8Y_URL,C8Y_USER" />

The user context will be persisted in your web browser's local storage.
:::

The very first step to enable %%te%% is to connect your device to the cloud.
* This is a 10 minutes operation to be done only once.
* It establishes a permanent connection from your device to the cloud end-point.
* This connection is secure (encrypted over TLS), and the two peers are identified by x509 certificates.
* Sending data to the cloud will then be as simple as sending data locally.

The focus is here on connecting to [Cumulocity](https://cumulocity.com/docs/sector/getting_started/).
See this [tutorial](connect-azure.md), if you want to connect Azure IoT instead.
See this [tutorial](connect-aws.md), if you want to connect AWS IoT instead.

Before you try to connect your device to Cumulocity, you need:
* The URL of your Cumulocity tenant (e.g. `eu-latest.cumulocity.com`).
* Access to the Cumulocity Device Management UI to register the device.

If not done yet, [install %%te%% on your device](../install/index.md).

There are two ways to connect the device:
* the [guided setup](#guided-setup), a single command which asks for the settings that it needs, or
* step by step, starting with [configuring the device](#configure-the-device).

Step by step, you use the [`tedge` command](../references/cli/index.md) to:
* [register and download the device certificate](connect-c8y.md#register-the-device-and-obtain-a-certificate),
* [connect the device](connect-c8y.md#connect-the-device), and
* [send your first telemetry data](#sending-your-first-telemetry-data).

:::tip
If you run into any errors, check the [Common errors](#common-errors) section to help diagnose and fix the problem.
:::

## Guided setup {#guided-setup}

:::note
The `tedge bootstrap` command is experimental: its flags and output may change in a future release.
:::

`tedge bootstrap` configures the device, obtains its credentials and connects it to Cumulocity.
It performs the same steps as the rest of this page, so you don't need to do both.

By default, the device certificate is requested from the Cumulocity Certificate Authority,
which a Tenant Manager must first [enable for the tenant](../references/certificate-management.md#enable-cumulocity-certificate-authority).

1. On the device, start the guided setup:

    ```sh
    sudo tedge bootstrap c8y
    ```

    If the Cumulocity URL is not configured yet, the command asks for:

    * how the device obtains its credentials: press Enter to use the Cumulocity Certificate Authority
    * the URL of your Cumulocity tenant
    * the device id
    * the type of the MQTT connection: press Enter to use Core MQTT
    * a one-time password: leave it empty, unless the device has already been registered in Cumulocity

    It then prints the equivalent command, which you can use with another `--device-id` to set up other devices without any questions:

    <UserContext>

    ```text title="Output"
    Running: tedge bootstrap c8y --url $C8Y_URL --register c8y-ca --device-id $DEVICE_ID --set c8y.mqtt_service.enabled=false
    ```

    </UserContext>

1. Open the registration URL printed by the command in a browser, and complete the device registration form

    The command waits up to 10 minutes for the device to be registered.
    It then downloads the certificate, connects the device and checks the connection.
    The URL is not printed if you entered a one-time password, as the device is then already registered.

Once the command has completed successfully, you can [send your first telemetry data](#sending-your-first-telemetry-data).

If a step fails or is interrupted, run the printed command again with `sudo`: the steps that are already done are kept.
The path of the log file is printed at the end of the run.

:::tip
Add `--dry-run` to see what the command would do without changing anything.
:::

See the [`tedge bootstrap` reference](../references/cli/tedge-bootstrap.md) for all of its options,
and [Extend: Bootstrap](../extend/bootstrap.md) to automate or customize the process.

## Configure the device {#configure-the-device}

To connect the device to the Cumulocity, one needs to set the URL of your Cumulocity tenant and the root certificate as below.

Set the URL of your Cumulocity tenant.

<UserContext>

```sh
sudo tedge config set c8y.url $C8Y_URL
```

</UserContext>

Set the path to the root certificate if necessary. The default is `/etc/ssl/certs`.

```sh
sudo tedge config set c8y.root_cert_path /etc/ssl/certs
```

This will set the root certificate path of the Cumulocity.
In most of the Linux flavors, the certificate will be present in `/etc/ssl/certs`. If you are having problems with
getting %%te%% to communicate with your cloud, then checkout our [guide](../operate/security/cloud-authentication.md) on managing root certificates on your operating system.

### Custom domain

If you are using the Cumulocity [custom domain feature](https://cumulocity.com/docs/enterprise-tenant/customization/#domain-name), then you need to set two urls instead of one, as the HTTP and MQTT endpoints on custom domains are different because the custom domain only applies to the HTTP endpoint. The MQTT endpoint must point to the underlying Cumulocity instance.

For example, below shows setting the HTTP and MQTT endpoints:

<UserContext>

```sh
tedge config set c8y.http "$C8Y_URL"
tedge config set c8y.mqtt "t12345.cumulocity.com:8883"
```

</UserContext>

:::tip
If you have `curl` and `jq` installed, then you can check if you are using a custom domain by executing the following command. If the response includes a different domain than the url used in the curl command, then you are using a custom domain, and you should use the output to set the `c8y.mqtt` thin-edge.io setting instead.

<UserContext>

```sh
curl -sfL https://$C8Y_URL/tenant/loginOptions | jq -r '.loginOptions[] | select(.loginRedirectDomain) | .loginRedirectDomain'
```
</UserContext>

:::


## Connecting to Cumulocity server signed with self-signed certificate

If the Cumulocity instance that you're connecting to, is signed with a self-signed certificate(eg: Cumulocity Edge instance),
then the path to that server certificate must be set as the c8y.root_cert_path as follows:

```sh
sudo tedge config set c8y.root_cert_path /path/to/the/self-signed/certificate
```

:::info
This is the certificate chain of the server and not the device's certificate kept at `/etc/tedge/device-certs` directory.
:::

If the Cumulocity server's certificate chain file isn't available locally, it can be downloaded using a web browser or using some other
third-party tools like openssl command to download the root certificate for a given instance:

<UserContext>

```sh
openssl s_client -connect $C8Y_URL:443 -showcerts 2>/dev/null </dev/null \
| awk '/-*BEGIN CERTIFICATE-*/{m=1; last_cert=""} m{last_cert=last_cert"\n"$0} m{if( /-*END CERTIFICATE-*/ ) m=0} END{ sub(/^\n/, "", last_cert); print last_cert}'
```

</UserContext>

## Register the device and obtain a certificate {#register-the-device-and-obtain-a-certificate}

%%te%% authenticates to Cumulocity using a X.509 device certificate. The recommended way to obtain one is via the [Cumulocity Certificate Authority](../operate/c8y/connect.md#cumulocity-certificate-authority): the CA's certificate is trusted by Cumulocity, and any device certificate it signs is automatically trusted — no per-device certificate upload required.

:::note
A Tenant Manager must create a CA certificate for the tenant before devices can use this feature. See the [Certificate Management Reference Guide](../references/certificate-management.md#enable-cumulocity-certificate-authority) for instructions.

If the Cumulocity CA feature is not available on your tenant, you can use a [self-signed certificate](#self-signed-certificate) instead, though this is only recommended for development and testing.
:::

1. On the device, run the following command to request the certificate:

    <UserContext>

    ```sh
    sudo tedge cert download c8y --device-id "$DEVICE_ID"
    ```

    </UserContext>

    A one-time password is generated, and the URL of the Cumulocity device registration page is printed:

    ```text title="Output"
    Register the device on example.cumulocity.com:

        device id:         my-device-01
        one-time password: CTodKOt02iaKIp6s9gTkECS5rkq0vnxv

        Open the following URL to register the device:

        https://example.cumulocity.com/apps/devicemanagement/index.html#/deviceregistration?externalId=my-device-01&one-time-password=CTodKOt02iaKIp6s9gTkECS5rkq0vnxv

    Waiting for the device to be registered ...
    ```

1. Open the printed URL in a browser and complete the device registration form

    The device id and the one-time password are pre-filled from the URL. Once the device is registered, the command running on the device downloads and stores the certificate.

    :::tip
    If the device has already been registered in Cumulocity, provide the one-time password given during the registration instead:

    <UserContext>

    ```sh
    sudo tedge cert download c8y --device-id "$DEVICE_ID" --prompt
    ```

    </UserContext>
    :::

### Alternative: self-signed certificate {#self-signed-certificate}

For development and testing purposes, you can create a self-signed certificate on the device and upload it directly to Cumulocity.

<UserContext>

```sh
sudo tedge cert create --device-id "$DEVICE_ID"
sudo tedge cert upload c8y --user "$C8Y_USER"
```

</UserContext>

:::note
`tedge cert upload` requires a Cumulocity user with the **Tenant Manager** Global Role. See the [401](#common-errors-401) and [403](#common-errors-403) error sections if you run into problems.
:::

For a full overview of all certificate options (including third-party CAs), see [Making the cloud trust the device](../operate/c8y/connect.md#making-the-cloud-trust-the-device).

## Connect the device

Now, you are ready to run `tedge connect c8y`.
This command configures the MQTT broker:
* to establish a permanent and secure connection to the cloud,
* to forward local messages to the cloud and vice versa.

Also, if you have installed `tedge-mapper`, this command starts and enables the tedge-mapper-c8y systemd service.
At last, it sends packets to Cumulocity to check the connection.
If your device is not yet registered, you will find the digital-twin created in your tenant after `tedge connect c8y`!

```sh
sudo tedge connect c8y
```

<UserContext>

```text title="Output"
Connecting to Cumulocity:
        mapper configuration file: /etc/tedge/mappers/c8y/mapper.toml
        device id: $DEVICE_ID
        cloud profile: <none>
        cloud host: $C8Y_URL:8883
        auth type: Certificate
        certificate file: /etc/tedge/device-certs/tedge-certificate.pem
        cryptoki: off
        bridge: built-in
        service manager: systemd
        mosquitto version: 2.0.21
        proxy: Not configured
Updating bridge rule templates... ✓
Creating device in Cumulocity cloud... ✓
Restarting mosquitto... ✓
Waiting for mosquitto to be listening for connections... ✓
Enabling tedge-mapper-c8y... ✓
Verifying device is connected to cloud... ✓
Checking Cumulocity is connected to intended tenant... ✓
Enabling tedge-agent... ✓
```

</UserContext>

If your device does not have internet access and you want to create the bridge configuration, you can run a `tedge connect c8y` with the `--offline` flag.

```sh
sudo tedge connect c8y --offline
```

<UserContext>

```text title="Output"
Connecting to Cumulocity:
        mapper configuration file: /etc/tedge/mappers/c8y/mapper.toml
        device id: $DEVICE_ID
        cloud profile: <none>
        cloud host: $C8Y_URL:8883
        auth type: Certificate
        certificate file: /etc/tedge/device-certs/tedge-certificate.pem
        cryptoki: off
        bridge: built-in
        service manager: systemd
        mosquitto version: 2.0.21
        proxy: Not configured
Updating bridge rule templates... ✓
Offline mode. Skipping device creation in Cumulocity cloud.
Restarting mosquitto... ✓
Waiting for mosquitto to be listening for connections... ✓
Enabling tedge-mapper-c8y... ✓
Enabling tedge-agent... ✓
```

</UserContext>

If the device certificate is trusted by Cumulocity, the %%te%% instance will automatically connect to the cloud once connectivity is restored.

## Sending your first telemetry data

Sending data to Cumulocity is done using MQTT over topics prefixed with `c8y`.
Any messages sent to one of these topics will be forwarded to Cumulocity.
The messages are expected to have a format specific to each topic.
Here, we use `tedge mqtt pub` a raw Cumulocity SmartRest message to be understood as a temperature of 20°C.

```sh te2mqtt formats=v1
tedge mqtt pub c8y/s/us 211,20
```

To check that this message has been received by Cumulocity,
navigate to:

Device Management &rarr; Devices &rarr; All devices &rarr; `device_id` &rarr; Measurements

You should observe a "temperature measurement" graph with the new data point.

## Common errors {#common-errors}

Below shows some common errors that can be experienced when trying to upload the device certificate or connect to Cumulocity.

### Connection closed by peer {#common-errors-closed-by-peer}

If you're using a VPN it is possible that it is blocking the outgoing Cumulocity MQTT port that %%te%% uses, and sometimes it is not so obvious that the communication is being blocked by the VPN or firewall as tools like netcat (`nc`) might show that the port is available, however this does not show what responded to the request (so it could be the VPN responding and not Cumulocity).

Use the following command to check if the Cumulocity URL and MQTT Port are reachable from the device.

```sh
openssl s_client -connect "$(tedge config get c8y.mqtt)" < /dev/null
```

The output of the command should print the information about the certificates of the URL and port that you are trying to connect to. If you don't see any information about the certificates (e.g. the `Certificate chain` section is missing), then it is likely that the VPN's configuration or firewall is routing or blocking the communication, so try the same command with the VPN switched off.

Below shows an example of what is expected when communicating with the `eu-latest.cumulocity.com` Cumulocity instance, not that the `CN=*.eu-latest.cumulocity.com` matches the URL that was being checked against.

```text title="Output"
Connecting to 172.65.163.117
CONNECTED(00000005)
depth=2 C=US, ST=Arizona, L=Scottsdale, O=GoDaddy.com, Inc., CN=Go Daddy Root Certificate Authority - G2
verify return:1
depth=1 C=US, ST=Arizona, L=Scottsdale, O=GoDaddy.com, Inc., OU=http://certs.godaddy.com/repository/, CN=Go Daddy Secure Certificate Authority - G2
verify return:1
depth=0 CN=*.eu-latest.cumulocity.com
verify return:1
---
Certificate chain
 0 s:CN=*.eu-latest.cumulocity.com
   i:C=US, ST=Arizona, L=Scottsdale, O=GoDaddy.com, Inc., OU=http://certs.godaddy.com/repository/, CN=Go Daddy Secure Certificate Authority - G2
   a:PKEY: rsaEncryption, 2048 (bit); sigalg: RSA-SHA256
   v:NotBefore: Dec 24 16:12:09 2024 GMT; NotAfter: Jan 25 16:12:09 2026 GMT
# ...
```

### InvalidCertificate(NotValidForName) {#common-errors-invalid-certificate}

If you receive the following error, then you are most likely using the [custom domain feature](https://cumulocity.com/docs/enterprise-tenant/customization/#domain-name), and should see the [custom domain instructions](#custom-domain) to configure the correct HTTP and MQTT endpoints.

```sh
ERROR: Custom { kind: InvalidData, error: InvalidCertificate(NotValidForName) }
Error: failed to connect to Cumulocity cloud.

Caused by:
    Connection check failed
```

### 401 - Unauthorized {#common-errors-401}

The 401 (Unauthorized) error applies when using `tedge cert upload c8y` (the [self-signed certificate path](#self-signed-certificate)). It means the user and/or password is invalid for the configured Cumulocity URL.

Check the following items to help you diagnose the root cause of the problem:

* Check the configured `c8y.url`. Copy/paste the url into a Web Browser to validate that it does open the intended Cumulocity tenant
* Check your username. The user/email is case-sensitive, so make sure the user matches your configured Cumulocity user
* Check your password. Use copy/paste to enter your password as this eliminates typos
* Check that you are not using a SSO user. SSO users are not permitted to use the REST API calls which the `tedge cert upload c8y` command is using. Please create a new Cumulocity user via the [Administration Page](https://cumulocity.com/docs/standard-tenant/managing-users/#to-add-a-user)


### 403 - Forbidden {#common-errors-403}

The 403 (Forbidden) error applies when using `tedge cert upload c8y` (the [self-signed certificate path](#self-signed-certificate)). It means your credentials are correct but your user does not have sufficient permissions to add a trusted certificate to Cumulocity.

Your Cumulocity user **MUST** be assigned the **Tenant Manager** Global Role in order to add new trusted certificates to Cumulocity. Global roles can be assigned to users via the Cumulocity **Administration** application under Accounts &rarr; Users &rarr; `<your username>` &rarr; Global Roles section. Below shows a screenshot of the **Tenant Manager** role that your user needs to be assigned to.

<p align="center">
    <img width="40%" src={require('./c8y-user-global-roles.png').default} alt="User Global Roles" />
</p>

Alternatively, you can explicitly add one of the following permissions to your Cumulocity user: `ROLE_TENANT_MANAGEMENT_ADMIN` OR `ROLE_TENANT_ADMIN`, however this method requires you to be familiar with the [Cumulocity OpenAPI](https://cumulocity.com/api/core/#operation/postTrustedCertificateCollectionResource).

If you are still having trouble, please check out the official [Cumulocity documentation](https://cumulocity.com/docs/device-integration/device-certificates/#upload-your-ca-certificate).


### Address is unreachable {#common-errors-unreachable}

If you are unable to reach Cumulocity, then it is likely that your device's network is not properly configured. This could be for many different reasons, however the following checks might help you spot where the mistake is:

* Can you ping a well known DNS server?

  ```
  ping 8.8.8.8
  ```

  The exact address is not that important, it used to see if a well established/reliable IP address is reachable from your device. You may need to adjust the IP address if your ISP (Internet Service Provider) blocks it for some reason.

* Can you reach another website?

  Using Google is helpful here, as it is generally available, though you can also choose another popular/highly available website for your test.

  ```sh
  curl google.com
  ```

* Check if the configured `c8y.url` is reachable by using curl

    ```sh title="bash"
    curl "https://$(tedge config get c8y.url)/tenant/loginOptions"
    ```

    If you are having problems resolving the `c8y.url` to an IP address, then it might be worthwhile considering manually adding a nameserver to the DNS configuration file as shown below:

    ```sh title="file: /etc/resolv.conf"
    nameserver 8.8.8.8
    ```


## Next Steps

You can now:
* learn how to [send various kind of telemetry data](send-measurements.md)
  using the cloud-agnostic [%%te%% JSON data format](../understand/thin-edge-json.md),
* or have a detailed view of the [topics mapped to and from Cumulocity](../references/mappers/mqtt-topics.md#cumulocity-mqtt-topics)
  if you prefer to use directly Cumulocity specific formats and protocols.
* learn how to [add custom fragments to cumulocity](../operate/c8y/custom-fragments.md).
