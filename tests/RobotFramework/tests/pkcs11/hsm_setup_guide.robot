*** Settings ***
Documentation       Follows the HSM setup guide (docs/src/references/hsm-support.md) step by step,
...                 running the commands as the guide shows them, to check that the guide works.

Resource            pkcs11_common.resource

Suite Setup         Custom Setup
Suite Teardown      Get Suite Logs

Test Tags           adapter:docker    theme:cryptoki


*** Test Cases ***
HSM Setup Guide Test
    # Step 1: Install and configure SoftHSM
    Execute Command    sudo apt-get install -y softhsm2
    Execute Command    sudo usermod -a -G softhsm tedge
    Execute Command    sudo usermod -a -G softhsm $(id -un)

    Execute Command    tedge config set device.cryptoki.module_path /lib/softhsm/libsofthsm2.so
    Execute Command    tedge config set device.cryptoki.pin 123456
    # difference from the guide: can't load dynamic library in test image, so use tedge-p11-server
    Execute Command    tedge config set device.cryptoki.mode socket
    # tedge-p11-server only reads its configuration and the tedge user's groups on startup
    Restart Service    tedge-p11-server

    ${tokens}=    Execute Command    tedge hsm list-tokens
    Should Contain    ${tokens}    <uninitialized>

    # Step 2: Initialize the token
    ${token_uri}=    Execute Command    tedge hsm init    strip=True
    Should Start With    ${token_uri}    pkcs11:
    Should Contain    ${token_uri}    token=tedge

    # Step 3: Generate a new keypair
    Execute Command    tedge hsm create-key "${token_uri}"
    ${key_uri}=    Execute Command    tedge config get device.key_uri    strip=True
    Should Start With    ${key_uri}    ${token_uri};

    # Step 4: Obtain a certificate
    ${credentials}=    Cumulocity.Bulk Register Device With Cumulocity CA    external_id=${DEVICE_SN}
    ${stderr}=    Execute Command
    ...    cmd=tedge cert download c8y --device-id "${DEVICE_SN}" --one-time-password '${credentials.one_time_password}' --retry-every 5s --max-timeout 60s
    ...    stdout=False
    ...    stderr=True
    Should Contain    ${stderr}    Certificate downloaded successfully

    # Step 5: Reconnect
    Execute Command    tedge config set mqtt.bridge.built_in true
    ${stderr}=    Tedge Reconnect Should Succeed
    Should Contain    ${stderr}    cryptoki: socket (key: ${key_uri})

What
    [Setup]    Custom Setup

    # Step 1: Install and configure SoftHSM
    Execute Command    sudo apt-get install -y softhsm2
    Execute Command    sudo usermod -a -G softhsm tedge
    Execute Command    sudo usermod -a -G softhsm $(id -un)

    Execute Command    tedge config set device.cryptoki.module_path /lib/softhsm/libsofthsm2.so
    Execute Command    tedge config set device.cryptoki.pin 123456
    # difference from the guide: can't load dynamic library in test image, so use tedge-p11-server
    Execute Command    tedge config set device.cryptoki.mode socket
    # tedge-p11-server only reads its configuration and the tedge user's groups on startup
    Restart Service    tedge-p11-server

    ${tokens}=    Execute Command    tedge hsm list-tokens
    Should Contain    ${tokens}    Slot 0
    Should Contain    ${tokens}    <uninitialized>

    # what the fuck?
    ${credentials}=    Cumulocity.Bulk Register Device With Cumulocity CA    external_id=${DEVICE_SN}
    ${stderr}=    Execute Command
    ...    cmd=tedge cert download c8y --device-id "${DEVICE_SN}" --one-time-password '${credentials.one_time_password}' --retry-every 5s --max-timeout 60s
    ...    stdout=False
    ...    stderr=True
    Should Contain    ${stderr}    Certificate downloaded successfully

    # Step 5: Reconnect
    Execute Command    tedge config set mqtt.bridge.built_in true
    ${stderr}=    Tedge Reconnect Should Succeed
    Should Contain    ${stderr}    cryptoki: socket (key:


*** Keywords ***
Custom Setup
    ${DEVICE_SN}=    Setup
    Set Suite Variable    $DEVICE_SN
    # The test image comes with SoftHSM2 already installed,
    # so remove it to check that the guide installs it
    Execute Command    sudo apt-get purge -y softhsm2 softhsm2-common libsofthsm2
    Execute Command    command -v softhsm2-util    exp_exit_code=!0
