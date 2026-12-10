*** Settings ***
Documentation       Keywords for testing `tedge hsm` commands when `device.cryptoki.uri` restricts the
...                 tokens and keys tedge-p11-server can use.
...
...                 list-tokens and list-keys with a URI ignore `device.cryptoki.uri`; list-keys without
...                 a URI only shows the keys matching it.
...                 For management requests (init, create-key, delete-key, change-pin) an attribute
...                 conflict between the request and configured URI returns an error. If the
...                 configured URI selects a key, management requests for other keys or for the token
...                 return an error too.

Resource            ../pkcs11_common.resource
Resource            ../create_key_hsm/create_key_hsm.resource


*** Keywords ***
Set up two tokens with a key each
    [Documentation]    Creates token1 and token2, with keys token1-key and token2-key respectively.
    ...    The config URI is unset while doing so, so the keys end up on the requested tokens.
    Execute Command    cmd=softhsm2-util --init-token --free --label token1 --pin=123456 --so-pin=123456
    Execute Command    cmd=softhsm2-util --init-token --free --label token2 --pin=123456 --so-pin=123456
    # restarts tedge-p11-server after creating the tokens, so it sees them
    Unset tedge-p11-server Uri
    Execute Command    cmd=tedge hsm create-key --type ecdsa --label token1-key "pkcs11:token=token1"
    Execute Command    cmd=tedge hsm create-key --type ecdsa --label token2-key "pkcs11:token=token2"
    Execute Command    cmd=tedge config unset device.key_uri

Set up an empty token
    [Arguments]    ${label}
    Execute Command
    ...    cmd=softhsm2-util --init-token --free --label ${label} --pin=123456 --so-pin=123456

Clean up tokens
    Unset tedge-p11-server Uri
    Execute Command    cmd=tedge config unset device.key_uri
    Execute Command    cmd=tedge config set device.cryptoki.pin 123456
    FOR    ${label}    IN    token1    token2    token3
        Execute Command    cmd=softhsm2-util --delete-token --token ${label} || true
    END

List all keys on token
    [Documentation]    Lists the keys on the token with the config URI unset, so all keys are listed.
    [Arguments]    ${token}    ${pin}=123456
    Unset tedge-p11-server Uri
    ${stdout}=    Execute Command    cmd=tedge hsm list-keys --pin ${pin} "pkcs11:token=${token}"
    RETURN    ${stdout}

List tokens ignoring the configured URI
    Set tedge-p11-server Uri    pkcs11:token=token2
    ${stdout}=    Execute Command    cmd=tedge hsm list-tokens
    Should Match Regexp    ${stdout}    Label:\\s+token1
    Should Match Regexp    ${stdout}    Label:\\s+token2

Initialize a token excluded by the configured URI
    Set tedge-p11-server Uri    pkcs11:token=token2
    Command Should Fail With
    ...    tedge hsm init --label token3
    ...    conflicts with the configured device.cryptoki.uri
    ${stdout}=    Execute Command    cmd=tedge hsm list-tokens
    Should Not Match Regexp    ${stdout}    Label:\\s+token3

Initialize the token selected by the configured URI
    Set tedge-p11-server Uri    pkcs11:token=token3
    ${stdout}=    Execute Command    cmd=tedge hsm init --label token3    strip=True
    Should Contain    ${stdout}    token=token3

List keys from a token excluded by the configured URI
    Set tedge-p11-server Uri    pkcs11:token=token2
    ${stdout}    ${stderr}=    Execute Command
    ...    cmd=tedge hsm list-keys "pkcs11:token=token1"
    ...    stdout=True
    ...    stderr=True
    Should Contain    ${stdout}    Label: token1-key
    Should Not Contain    ${stdout}    Label: token2-key
    Should Not Contain    ${stderr}    Note:

List keys without a URI when the configured URI selects a key
    Execute Command
    ...    cmd=tedge hsm create-key --type ecdsa --label token2-other-key "pkcs11:token=token2"
    Execute Command    cmd=tedge config unset device.key_uri
    Set tedge-p11-server Uri    pkcs11:token=token2;object=token2-key
    ${stdout}    ${stderr}=    Execute Command    cmd=tedge hsm list-keys    stdout=True    stderr=True
    Should Contain    ${stdout}    Label: token2-key
    Should Contain    ${stdout}    Label: token2-other-key

List keys by slot id
    ${slot}=    Execute Command
    ...    cmd=tedge hsm list-tokens | grep -B1 -E 'Label: +token2$' | head -1 | awk '{print $2}'
    ...    strip=True
    ${stdout}=    Execute Command    cmd=tedge hsm list-keys "pkcs11:slot-id=${slot}"
    Should Contain    ${stdout}    Label: token2-key
    Should Not Contain    ${stdout}    Label: token1-key

Delete a key from a token excluded by the configured URI
    Set tedge-p11-server Uri    pkcs11:token=token2
    Command Should Fail With
    ...    tedge hsm delete-key --force --label token2-key "pkcs11:token=token1"
    ...    conflicts with the configured device.cryptoki.uri
    ${keys}=    List all keys on token    token2
    Should Contain    ${keys}    Label: token2-key

Delete a key overridden by the configured URI
    Set tedge-p11-server Uri    pkcs11:token=token2;object=token2-key
    Command Should Fail With
    ...    tedge hsm delete-key --force --label other-key "pkcs11:token=token2"
    ...    conflicts with the configured device.cryptoki.uri
    ${keys}=    List all keys on token    token2
    Should Contain    ${keys}    Label: token2-key

Delete a key selected by the configured URI
    Set tedge-p11-server Uri    pkcs11:token=token2
    Execute Command    cmd=tedge hsm delete-key --force --label token2-key
    ${keys}=    List all keys on token    token2
    Should Not Contain    ${keys}    Label: token2-key
    ${keys}=    List all keys on token    token1
    Should Contain    ${keys}    Label: token1-key

Create a key on a token excluded by the configured URI
    Set tedge-p11-server Uri    pkcs11:token=token2
    Command Should Fail With
    ...    tedge hsm create-key --type ecdsa --label new-key "pkcs11:token=token1"
    ...    conflicts with the configured device.cryptoki.uri
    ${keys}=    List all keys on token    token2
    Should Not Contain    ${keys}    Label: new-key
    Execute Command    cmd=tedge config get device.key_uri    exp_exit_code=!0

Create a key when the configured URI selects an empty token
    Set up an empty token    token3
    Set tedge-p11-server Uri    pkcs11:token=token3
    Command Should Fail With
    ...    tedge hsm create-key --type ecdsa --label new-key "pkcs11:token=token1"
    ...    conflicts with the configured device.cryptoki.uri
    ${keys}=    List all keys on token    token3
    Should Not Contain    ${keys}    Label: new-key
    ${keys}=    List all keys on token    token1
    Should Not Contain    ${keys}    Label: new-key

Create a key whose label is overridden by the configured URI
    Set tedge-p11-server Uri    pkcs11:token=token2;object=token2-key
    Command Should Fail With
    ...    tedge hsm create-key --type ecdsa --label new-key "pkcs11:token=token2"
    ...    conflicts with the configured device.cryptoki.uri
    ${keys}=    List all keys on token    token2
    Should Not Contain    ${keys}    Label: new-key

Change the PIN of a token excluded by the configured URI
    Set tedge-p11-server Uri    pkcs11:token=token2
    Command Should Fail With
    ...    tedge hsm change-pin --current-pin 123456 --new-pin 654321 "pkcs11:token=token1"
    ...    conflicts with the configured device.cryptoki.uri
    List all keys on token    token2    pin=123456

Change the PIN when the configured URI selects an empty token
    Set up an empty token    token3
    Set tedge-p11-server Uri    pkcs11:token=token3
    Command Should Fail With
    ...    tedge hsm change-pin --current-pin 123456 --new-pin 654321 "pkcs11:token=token1"
    ...    conflicts with the configured device.cryptoki.uri
    List all keys on token    token3    pin=123456

Reset the PIN of a token excluded by the configured URI
    Set tedge-p11-server Uri    pkcs11:token=token2
    Command Should Fail With
    ...    tedge hsm change-pin --reset --so-pin 123456 --new-pin 654321 "pkcs11:token=token1"
    ...    conflicts with the configured device.cryptoki.uri
    List all keys on token    token2    pin=123456

Create a CSR without a key URI when the configured URI selects a key
    Set tedge-p11-server Uri    pkcs11:token=token2;object=token2-key
    Command Should Fail With
    ...    tedge cert create-csr --device-id test-device --output-path /tmp/test-device.csr
    ...    which selects a single key
    Execute Command    cmd=test ! -e /tmp/test-device.csr
    [Teardown]    Execute Command    cmd=rm -f /tmp/test-device.csr

Create a CSR without a key URI when the configured URI selects a token
    Set tedge-p11-server Uri    pkcs11:token=token2
    Execute Command    cmd=tedge cert create-csr --device-id test-device --output-path /tmp/test-device.csr
    Execute Command    cmd=openssl req -in /tmp/test-device.csr -noout -verify
    [Teardown]    Execute Command    cmd=rm -f /tmp/test-device.csr

Change the PIN of the token when the configured URI selects a key
    Set tedge-p11-server Uri    pkcs11:token=token2;object=token2-key
    Command Should Fail With
    ...    tedge hsm change-pin --current-pin 123456 --new-pin 654321 "pkcs11:token=token2"
    ...    which selects a single key
    List all keys on token    token2    pin=123456

Change the PIN of the token selected by the configured URI
    Set tedge-p11-server Uri    pkcs11:token=token2
    Execute Command    cmd=tedge hsm change-pin --current-pin 123456 --new-pin 654321 "pkcs11:token=token2"
    List all keys on token    token2    pin=654321

Change the PIN of a token excluded by the configured URI by slot id
    ${slot}=    Execute Command
    ...    cmd=tedge hsm list-tokens | grep -B1 -E 'Label: +token1$' | head -1 | awk '{print $2}'
    ...    strip=True
    Set tedge-p11-server Uri    pkcs11:token=token2
    Execute Command
    ...    cmd=tedge hsm change-pin --current-pin 123456 --new-pin 654321 "pkcs11:slot-id=${slot}"
    ...    exp_exit_code=!0
    List all keys on token    token2    pin=123456
    List all keys on token    token1    pin=123456
