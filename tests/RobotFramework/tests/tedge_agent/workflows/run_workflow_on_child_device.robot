*** Settings ***
Resource            ../../../resources/common.resource
Library             ThinEdgeIO

Suite Setup         Custom Setup
Suite Teardown      Get Suite Logs    name=${PARENT_SN}

Test Tags           theme:tedge_agent


*** Variables ***
${PARENT_IP}    ${EMPTY}
${PARENT_SN}    ${EMPTY}
${CHILD_SN}     ${EMPTY}
${NESTED_SN}    ${EMPTY}


*** Test Cases ***
Run workflow on child device
    Service Health Status Should Be Up    tedge-agent    device=${CHILD_SN}

    Set Device Context    ${PARENT_SN}
    Should Have Retained MQTT Messages
    ...    te/device/${CHILD_SN}///cmd/user-command
    ...    message_pattern=^{}$
    Execute Command
    ...    tedge mqtt pub --retain te/device/${CHILD_SN}///cmd/user-command/child-test-1 '{"status":"init"}'
    Should Have MQTT Messages
    ...    te/device/${CHILD_SN}///cmd/user-command/child-test-1
    ...    message_pattern=.*successful.*

    Set Device Context    ${CHILD_SN}
    ${workflow_log}=    Execute Command    cat /var/log/tedge/agent/workflow-user-command-child-test-1.log
    Should Contain    ${workflow_log}    item="user-command":"first-version"

Pass the data of the target entity to a workflow on child device
    Service Health Status Should Be Up    tedge-agent    device=${CHILD_SN}

    Set Device Context    ${PARENT_SN}
    Should Have Retained MQTT Messages
    ...    te/device/${CHILD_SN}///cmd/entity-data
    ...    message_pattern=^{}$
    Execute Command    tedge mqtt pub --retain te/device/${CHILD_SN}///twin/robot_version '"1.2.3"'
    Execute Command
    ...    tedge mqtt pub --retain te/device/${CHILD_SN}///cmd/entity-data/child-entity-1 '{"status":"init"}'
    ${messages}=    Should Have MQTT Messages
    ...    te/device/${CHILD_SN}///cmd/entity-data/child-entity-1
    ...    message_pattern=.*successful.*
    ...    maximum=1
    Should Contain    ${messages[0]}    item="topic_id":"device/${CHILD_SN}//"
    Should Contain    ${messages[0]}    item="type":"child-device"
    Should Contain    ${messages[0]}    item="version":"1.2.3"

Run control command on child device
    Set Device Context    ${CHILD_SN}
    ${pid_before}=    Get Service PID    sleeper

    Set Device Context    ${PARENT_SN}
    Register Entity    device/${CHILD_SN}/service/sleeper    service    device/${CHILD_SN}//
    Execute Command
    ...    tedge mqtt pub --retain te/device/${CHILD_SN}/service/sleeper/cmd/control/child-service-1 '{"status":"init","action":"restart","serviceName":"sleeper","serviceType":"service"}'
    Should Have MQTT Messages
    ...    te/device/${CHILD_SN}/service/sleeper/cmd/control/child-service-1
    ...    message_pattern=.*successful.*
    ...    maximum=1

    Set Device Context    ${CHILD_SN}
    ${pid_after}=    Get Service PID    sleeper
    Should Not Be Equal    ${pid_before}    ${pid_after}
    Execute Command    tedge mqtt pub --retain te/device/${CHILD_SN}/service/sleeper/cmd/control/child-service-1 ''

Run control command on nested child device
    Service Health Status Should Be Up    tedge-agent    device=${NESTED_SN}

    Set Device Context    ${NESTED_SN}
    ${pid_before}=    Get Service PID    sleeper

    Set Device Context    ${PARENT_SN}
    Register Entity    device/${NESTED_SN}/service/sleeper    service    device/${NESTED_SN}//
    Execute Command
    ...    tedge mqtt pub --retain te/device/${NESTED_SN}/service/sleeper/cmd/control/nested-service-1 '{"status":"init","action":"restart","serviceName":"sleeper","serviceType":"service"}'
    Should Have MQTT Messages
    ...    te/device/${NESTED_SN}/service/sleeper/cmd/control/nested-service-1
    ...    message_pattern=.*successful.*
    ...    maximum=1

    Set Device Context    ${NESTED_SN}
    ${pid_after}=    Get Service PID    sleeper
    Should Not Be Equal    ${pid_before}    ${pid_after}
    Execute Command    tedge mqtt pub --retain te/device/${NESTED_SN}/service/sleeper/cmd/control/nested-service-1 ''

A child device agent ignores a command addressed to an unknown entity
    # The agent of a child device looks up the target of every command in the entity store of the main device,
    # to run the commands of its own services
    Set Device Context    ${CHILD_SN}
    ${start_time}=    Get Unix Timestamp
    Execute Command
    ...    tedge mqtt pub te/device/unknown-${CHILD_SN}///cmd/user-command/unknown-1 '{"status":"init"}'
    Wait Until Keyword Succeeds    10s    1s
    ...    Agent Should Have Logged Since
    ...    ${start_time}
    ...    Ignoring the command addressed to device/unknown-${CHILD_SN}//: no such entity is registered
    ${journal_log}=    Execute Command    journalctl -u tedge-agent --since "@${start_time}" --no-pager
    Should Not Contain    ${journal_log}    Failed to read the registration data


*** Keywords ***
Custom Setup
    # Parent
    ${parent_sn}=    Setup    skip_bootstrap=False
    Set Suite Variable    $PARENT_SN    ${parent_sn}

    ${parent_ip}=    Get IP Address
    Set Suite Variable    $PARENT_IP    ${parent_ip}

    Set Device Context    ${PARENT_SN}
    Execute Command    tedge config set mqtt.external.bind.address ${PARENT_IP}
    Execute Command    tedge config set mqtt.external.bind.port 1883
    Execute Command    tedge config set http.bind.address 0.0.0.0
    Execute Command    tedge reconnect c8y
    Restart Service    tedge-agent

    # Child
    ${child_sn}=    Setup Child Device
    Set Suite Variable    $CHILD_SN    ${child_sn}
    Set Device Context    ${CHILD_SN}
    Transfer To Device    ${CURDIR}/echo-as-json.sh    /etc/tedge/operations/
    Transfer To Device    ${CURDIR}/user-command-v1.toml    /etc/tedge/operations/user-command.toml
    Transfer To Device    ${CURDIR}/entity-data.toml    /etc/tedge/operations/
    Start Service    tedge-agent

    # Nested child
    ${nested_sn}=    Setup Child Device
    Set Suite Variable    $NESTED_SN    ${nested_sn}
    Set Device Context    ${PARENT_SN}
    Register Entity    device/${NESTED_SN}//    child-device    device/${CHILD_SN}//
    Set Device Context    ${NESTED_SN}
    Start Service    tedge-agent

Agent Should Have Logged Since
    [Arguments]    ${start_time}    ${expected}
    ${journal_log}=    Execute Command    journalctl -u tedge-agent --since "@${start_time}" --no-pager
    Should Contain    ${journal_log}    ${expected}

Setup Child Device
    ${device_sn}=    Setup    skip_bootstrap=True
    Set Device Context    ${device_sn}

    Execute Command    dpkg -i packages/tedge_*.deb
    Execute Command    dpkg -i packages/tedge-agent_*.deb

    Execute Command    tedge config set mqtt.client.host ${PARENT_IP}
    Execute Command    tedge config set mqtt.client.port 1883
    Execute Command    tedge config set http.client.host ${PARENT_IP}
    Execute Command    tedge config set mqtt.topic_root te
    Execute Command    tedge config set mqtt.device_topic_id "device/${device_sn}//"

    Transfer To Device    ${CURDIR}/service_control/sleeper.service    /etc/systemd/system/
    Execute Command    systemctl daemon-reload && systemctl start sleeper
    RETURN    ${device_sn}
