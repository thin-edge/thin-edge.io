*** Settings ***
Resource            ../../../resources/common.resource
Library             String
Library             JSONLibrary
Library             Cumulocity
Library             ThinEdgeIO

Suite Setup         Custom Setup
Test Teardown       Get Logs    name=${PARENT_SN}

Test Tags           theme:firmware    theme:childdevices


*** Variables ***
${PARENT_IP}                ${EMPTY}
${HTTP_PORT}                8000

${PARENT_SN}                ${EMPTY}
${CHILD_SN}                 ${EMPTY}

${op_id}                    ${EMPTY}
${cache_key}                ${EMPTY}
${file_url}                 ${EMPTY}
${file_transfer_url}        ${EMPTY}
${file_creation_time}       ${EMPTY}


*** Test Cases ***
Prerequisite Parent
    Set Device Context    ${PARENT_SN}    # Creates ssh connection to the parent device
    Execute Command    sudo tedge disconnect c8y

    Delete child related content    # Delete any previous created child related configuration files/folders on the parent device
    Check for child related content    # Checks if folders that will trigger child device creation are existing
    Set external MQTT bind address    # Setting external MQTT bind address which child will use for communication
    Set external MQTT port    # Setting external MQTT port which child will use for communication Default:1883

    Sleep    3s
    Restart Service    tedge-agent
    Execute Command    sudo tedge connect c8y
    Restart Firmware plugin    # Stop and Start c8y-firmware-plugin
    Cumulocity.Log Device Info

Prerequisite Child
    Child device delete firmware file    # Delete previous downloaded firmware file
    Create child device    # Let mapper to create a child device
    Validate child Name    # This is to check the existence of the bug: https://github.com/thin-edge/thin-edge.io/issues/1569

Child device firmware update
    Upload binary to Cumulocity
    ${OPERATION_FILTER_DATE_FROM}=    ThinEdgeIO.Get Unix Timestamp
    Create c8y_Firmware operation
    Validate firmware update request    ${OPERATION_FILTER_DATE_FROM}
    Child device response on update request    # Child device is sending 'executing' and 'successful' MQTT responses
    Validate Cumulocity operation status and MO

Child device firmware update with cache
    Get timestamp of cache
    ${OPERATION_FILTER_DATE_FROM}=    ThinEdgeIO.Get Unix Timestamp
    Create c8y_Firmware operation
    Validate firmware update request    ${OPERATION_FILTER_DATE_FROM}
    Child device response on update request    # Child device is sending 'executing' and 'successful' MQTT responses
    Validate Cumulocity operation status and MO
    Validate if file is not newly downloaded

Child device firmware update when the File Transfer Service uses HTTPS
    Enable HTTPS on the File Transfer Service
    Child device delete firmware file
    ${OPERATION_FILTER_DATE_FROM}=    ThinEdgeIO.Get Unix Timestamp
    Create c8y_Firmware operation
    Validate firmware update request    ${OPERATION_FILTER_DATE_FROM}    scheme=https
    # curl runs without -L: the URL must work without a redirect
    Child device response on update request    curl_options=--cacert /etc/tedge/tedge-http.crt
    Child device should have the firmware file
    Validate Cumulocity operation status and MO
    [Teardown]    Run Keywords    Get Logs    name=${PARENT_SN}    AND    Disable HTTPS on the File Transfer Service


*** Keywords ***
Delete child related content
    Execute Command    sudo rm -rf /etc/tedge/operations/c8y/TST*    # if folder exists, child device will be created
    Execute Command    sudo rm -rf /etc/tedge/c8y/TST*    # if folder exists, child device will be created
    Execute Command    sudo rm -rf /var/tedge/file-transfer/*
    Execute Command    sudo rm -rf /var/tedge/cache/*
    Execute Command    sudo rm -rf /var/tedge/firmware/*

Check for child related content
    Set Device Context    ${PARENT_SN}
    Directory Should Not Have Sub Directories    /etc/tedge/operations/c8y
    Directory Should Not Have Sub Directories    /etc/tedge/c8y
    Directory Should Not Have Sub Directories    /var/tedge/file-transfer
    Directory Should Be Empty    /var/tedge/cache
    Directory Should Be Empty    /var/tedge/firmware

Set external MQTT bind address
    Set Device Context    ${PARENT_SN}
    Execute Command    sudo tedge config set mqtt.external.bind.address ${PARENT_IP}
    Execute Command    sudo tedge config set http.client.host ${PARENT_IP}

Set external MQTT port
    Set Device Context    ${PARENT_SN}
    Execute Command    sudo tedge config set mqtt.external.bind.port 1883

Restart Firmware plugin
    ThinEdgeIO.Restart Service    c8y-firmware-plugin.service

Child device delete firmware file
    Set Device Context    ${CHILD_SN}
    Execute Command    sudo rm -f firmware1

Create child device
    Set Device Context    ${PARENT_SN}
    Execute Command    mkdir -p /etc/tedge/operations/c8y/${CHILD_SN}
    ThinEdgeIO.Transfer To Device    ${CURDIR}/c8y_Firmware    /etc/tedge/operations/c8y/${CHILD_SN}/
    Execute Command    tedge mqtt pub --retain 'te/device/${CHILD_SN}//' '{"@type":"child-device","@id":"${CHILD_SN}"}'
    Execute Command    tedge mqtt pub --retain 'te/device/${CHILD_SN}///cmd/firmware_update' ''
    Cumulocity.Device Should Exist    ${CHILD_SN}

Validate child Name
    ${child_mo}=    Cumulocity.Device Should Have Fragments    name
    Should Be Equal    device_${PARENT_SN}    ${child_mo["owner"]}    # The parent is the owner of the child

Get timestamp of cache
    Set Device Context    ${PARENT_SN}
    ${file_creation_time}=    Execute Command    date -r /var/tedge/cache/${cache_key}
    Set Suite Variable    $file_creation_time

Upload binary to Cumulocity
    ${file_url}=    Cumulocity.Create Inventory Binary    firmware1.txt    firmware1    file=${CURDIR}/firmware1.txt
    Set Suite Variable    $file_url

Create c8y_Firmware operation
    ${operation}=    Cumulocity.Install Firmware    firmware1    1.0    ${file_url}
    Set Suite Variable    $operation
    Set Device Context    ${PARENT_SN}
    Should Have MQTT Messages    c8y/devicecontrol/notifications    message_contains=${operation.id}

Validate if file is not newly downloaded
    Set Device Context    ${PARENT_SN}
    ${file_creation_time_new}=    Execute Command    date -r /var/tedge/cache/${cache_key}
    Should Be Equal    ${file_creation_time}    ${file_creation_time_new}

Validate firmware update request
    [Arguments]    ${operation_filter_date_from}    ${scheme}=http
    Set Device Context    ${PARENT_SN}
    # Wait for the first request, as a resend with a higher attempt can be published before it
    ThinEdgeIO.Should Have MQTT Messages
    ...    topic=tedge/${CHILD_SN}/commands/req/firmware_update
    ...    date_from=${operation_filter_date_from}
    ...    message_pattern="attempt":\\s*1\\b
    ${listen}=    ThinEdgeIO.Should Have MQTT Messages
    ...    topic=tedge/${CHILD_SN}/commands/req/firmware_update
    ...    date_from=${operation_filter_date_from}

    # When Cumulocity delivers the operation twice, the plugin resends the same request with a higher attempt.
    # A request with another id means that the plugin started a second operation.
    ${requests}=    Evaluate    [json.loads(message) for message in $listen]    modules=json
    ${ids}=    Evaluate    sorted({request["id"] for request in $requests})
    Length Should Be    ${ids}    1    msg=Expected a single firmware update request, got ids: ${ids}
    ${message}=    Evaluate    next(request for request in $requests if request["attempt"] == 1)

    Should Not Be Empty    ${message["id"]}
    Should Be Equal    ${message["name"]}    firmware1
    Should Be Equal    ${message["version"]}    1.0
    Should Be Equal    ${message["sha256"]}    4b0126519dfc1a3023851bfcc5b312b20fc80452256f7f40a5d8722765500ba9
    Should Match Regexp
    ...    ${message["url"]}
    ...    ^${scheme}://${PARENT_IP}:${HTTP_PORT}/te/v1/files/${CHILD_SN}/firmware_update/[0-9A-Za-z]+$

    ${cache_key}=    Get Regexp Matches
    ...    ${message["url"]}
    ...    ^${scheme}://${PARENT_IP}:${HTTP_PORT}/te/v1/files/${CHILD_SN}/firmware_update/([0-9A-Za-z]+)$
    ...    1

    Set Suite Variable    $op_id    ${message["id"]}
    Set Suite Variable    $file_transfer_url    ${message["url"]}
    Set Suite Variable    $cache_key    ${cache_key[0]}

Child device response on update request
    [Arguments]    ${curl_options}=${EMPTY}
    Set Device Context    ${CHILD_SN}
    Set Test Variable    $topic_res    tedge/${CHILD_SN}/commands/res/firmware_update

    Execute Command    mosquitto_pub -h ${PARENT_IP} -t ${topic_res} -m '{"id":"${op_id}", "status":"executing"}'
    Execute Command    curl ${curl_options} ${file_transfer_url} --output firmware1
    Execute Command    mosquitto_pub -h ${PARENT_IP} -t ${topic_res} -m '{"id":"${op_id}", "status":"successful"}'

Child device should have the firmware file
    Set Device Context    ${CHILD_SN}
    ${checksum}=    Execute Command    sha256sum firmware1 | cut -d' ' -f1    strip=${True}
    Should Be Equal    ${checksum}    4b0126519dfc1a3023851bfcc5b312b20fc80452256f7f40a5d8722765500ba9

Enable HTTPS on the File Transfer Service
    Set Device Context    ${PARENT_SN}
    Execute Command
    ...    cmd=openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=${PARENT_IP} -addext subjectAltName=IP:${PARENT_IP} -keyout /etc/tedge/tedge-http.key -out /etc/tedge/tedge-http.crt
    Execute Command    chown tedge:tedge /etc/tedge/tedge-http.key /etc/tedge/tedge-http.crt
    Execute Command    sudo tedge config set http.cert_path /etc/tedge/tedge-http.crt
    Execute Command    sudo tedge config set http.key_path /etc/tedge/tedge-http.key
    Restart Service    tedge-agent
    ${restart_time}=    ThinEdgeIO.Get Unix Timestamp
    Restart Firmware plugin
    # On startup, the plugin asks Cumulocity for its pending operations (500).
    # An operation created before Cumulocity answers is delivered twice, so create it only after this request.
    Should Have MQTT Messages    c8y/s/us    message_pattern=^500$    date_from=${restart_time}
    ${certificate}=    Execute Command    cat /etc/tedge/tedge-http.crt
    Set Device Context    ${CHILD_SN}
    Execute Command    echo "${certificate}" > /etc/tedge/tedge-http.crt

Disable HTTPS on the File Transfer Service
    Set Device Context    ${PARENT_SN}
    Execute Command    sudo tedge config unset http.cert_path
    Execute Command    sudo tedge config unset http.key_path
    Restart Service    tedge-agent
    Restart Firmware plugin

Validate Cumulocity operation status and MO
    Cumulocity.Operation Should Be SUCCESSFUL    ${operation}
    Cumulocity.Device Should Have Firmware    firmware1    version=1.0    url=${file_url}

Custom Setup
    # Parent
    ${parent_sn}=    Setup    skip_bootstrap=False
    Set Suite Variable    $PARENT_SN    ${parent_sn}

    ${parent_ip}=    Get IP Address
    Set Suite Variable    $PARENT_IP    ${parent_ip}

    # Child
    ${child_sn}=    Setup    skip_bootstrap=True
    Set Suite Variable    $CHILD_SN    ${child_sn}
