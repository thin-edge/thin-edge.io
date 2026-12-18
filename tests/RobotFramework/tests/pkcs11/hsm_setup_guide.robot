*** Settings ***
Documentation       Follows the HSM setup guide (docs/src/references/hsm-support.md) step by step,
...                 running the commands as the guide shows them, to check that the guide works.

Resource            pkcs11_common.resource

Test Setup          Custom Setup
Test Teardown       Get Logs

Test Tags           adapter:docker    theme:cryptoki


*** Test Cases ***
Setup guide
    Install And Configure SoftHSM

    # Step 2: Create a key and renew the certificate
    Execute Command    sudo tedge hsm create-key
    ${key_uri}=    Execute Command    tedge config get device.key_uri    strip=True
    Should Contain    ${key_uri}    token=tedge;
    Execute Command    sudo tedge cert renew c8y

    # Step 3: Reconnect
    Execute Command    sudo tedge config set mqtt.bridge.built_in true
    ${stderr}=    Tedge Reconnect Should Succeed
    Should Contain    ${stderr}    cryptoki: socket (key: ${key_uri})
    Should Contain    ${stderr}    The new certificate is now the active certificate

Setup guide with manual token initialization and key creation
    Install And Configure SoftHSM

    # Alternative step 1: Initialize the token
    ${token_uri}=    Execute Command    sudo tedge hsm init    strip=True
    Should Start With    ${token_uri}    pkcs11:
    Should Contain    ${token_uri}    token=tedge

    # Alternative step 2: Generate a new keypair
    Execute Command    sudo tedge hsm create-key "${token_uri}"
    ${key_uri}=    Execute Command    tedge config get device.key_uri    strip=True
    Should Start With    ${key_uri}    ${token_uri};

    # Step 2: Renew the certificate
    Execute Command    sudo tedge cert renew c8y

    # Step 3: Reconnect
    Execute Command    sudo tedge config set mqtt.bridge.built_in true
    ${stderr}=    Tedge Reconnect Should Succeed
    Should Contain    ${stderr}    cryptoki: socket (key: ${key_uri})
    Should Contain    ${stderr}    The new certificate is now the active certificate

Setup guide with certificate download for a new device
    Install And Configure SoftHSM

    # Step 2 tip: `tedge cert download c8y` creates the key on the token
    ${credentials}=    Cumulocity.Bulk Register Device With Cumulocity CA    external_id=${DEVICE_SN}
    ${stderr}=    Execute Command
    ...    cmd=sudo tedge cert download c8y --device-id "${DEVICE_SN}" --one-time-password '${credentials.one_time_password}' --retry-every 5s --max-timeout 60s
    ...    stdout=False
    ...    stderr=True
    Should Contain    ${stderr}    No private key was found on the PKCS #11 token; creating one automatically.
    Should Contain    ${stderr}    Certificate downloaded successfully
    ${key_uri}=    Execute Command    tedge config get c8y.device.key_uri    strip=True
    Should Contain    ${key_uri}    token=tedge;

    # Step 3: Reconnect
    Execute Command    sudo tedge config set mqtt.bridge.built_in true
    ${stderr}=    Tedge Reconnect Should Succeed
    Should Contain    ${stderr}    cryptoki: socket (key: ${key_uri})


*** Keywords ***
Custom Setup
    # The guide starts from a device that is registered and connected using a private key file,
    # which is the state Setup leaves the device in
    ${DEVICE_SN}=    Setup
    Set Test Variable    $DEVICE_SN
    # The test image comes with SoftHSM2 already installed,
    # so remove it to check that the guide installs it
    Execute Command    sudo apt-get purge -y softhsm2 softhsm2-common libsofthsm2
    Execute Command    command -v softhsm2-util    exp_exit_code=!0

Install And Configure SoftHSM
    # Step 1: Install and configure SoftHSM
    # tedge-p11-server is already installed in the test image, from the packages under test
    Execute Command    sudo apt-get install -y softhsm2 tedge-p11-server
    Execute Command    sudo tedge config set device.cryptoki.mode socket
    Execute Command    sudo tedge config set device.cryptoki.module_path /lib/softhsm/libsofthsm2.so
    Execute Command    sudo tedge config set device.cryptoki.pin 123456
    Execute Command    sudo systemctl restart tedge-p11-server

    ${tokens}=    Execute Command    sudo tedge hsm list-tokens
    Should Contain    ${tokens}    <uninitialized>
