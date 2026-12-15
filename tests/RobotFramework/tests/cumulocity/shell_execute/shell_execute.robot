*** Settings ***
Resource            ../../../resources/common.resource
Library             Cumulocity
Library             ThinEdgeIO

Test Setup          Custom Setup
Test Teardown       Get Logs

Test Tags           theme:c8y    theme:troubleshooting


*** Test Cases ***
Supports the c8y_Command operation out of the box
    Cumulocity.Should Contain Supported Operations    c8y_Command
    File Should Exist    /etc/tedge/operations/shell_execute.toml
    File Should Exist    /etc/tedge/operations/c8y/c8y_Command.template
    Symlink Should Exist    /etc/tedge/operations/c8y/c8y_Command

Executes a command and reports its output
    ${operation}=    Cumulocity.Create Operation
    ...    description=echo helloworld
    ...    fragments={"c8y_Command":{"text":"echo helloworld"}}
    Operation Should Be SUCCESSFUL    ${operation}
    Should Be Equal    ${operation.to_json()["c8y_Command"]["result"]}    helloworld\n

Fails when the command returns a non-zero exit code
    ${operation}=    Cumulocity.Create Operation
    ...    description=failing command
    ...    fragments={"c8y_Command":{"text":"echo oops >&2; exit 1"}}
    Operation Should Be FAILED    ${operation}    failure_reason=.*Command returned exit code 1: oops.*

Truncates an output larger than the configured limit
    Execute Command    tedge config set shell.max_output_size 64
    ${operation}=    Cumulocity.Create Operation
    ...    description=print a large output
    ...    fragments={"c8y_Command":{"text":"yes hello | head -n 1000"}}
    Operation Should Be SUCCESSFUL    ${operation}
    Should Contain
    ...    ${operation.to_json()["c8y_Command"]["result"]}
    ...    <the output has been truncated after 64 bytes>

Reports a large non ASCII output without crashing the mapper
    [Documentation]    The result is trimmed by the mapper to fit the Cumulocity payload limit,
    ...    which must not cut a multi byte character in half
    Execute Command    tedge config set shell.max_output_size 65536
    ${operation}=    Cumulocity.Create Operation
    ...    description=print a large non ascii output
    ...    fragments={"c8y_Command":{"text":"yes 'éé' | head -n 20000"}}
    Operation Should Be SUCCESSFUL    ${operation}
    Service Health Status Should Be Up    tedge-mapper-c8y

Terminates the command and the processes it started when the timeout expires
    Execute Command    tedge config set shell.timeout 5s
    ${operation}=    Cumulocity.Create Operation
    ...    description=long running command
    ...    fragments={"c8y_Command":{"text":"echo started; sleep 1234 & sleep 1235"}}
    Operation Should Be FAILED    ${operation}    failure_reason=.*Command timed out after 5s: started.*    timeout=30
    Execute Command    pgrep -f 'sleep 123[45]'    exp_exit_code=1

Restarting tedge-agent from a command is reported as interrupted and is not repeated
    Execute Command
    ...    cmd=echo 'tedge ALL = (ALL) NOPASSWD:SETENV: /usr/bin/systemctl' > /etc/sudoers.d/tedge-shell-execute
    ${pid_before}=    Get Service PID    tedge-agent
    ${operation}=    Cumulocity.Create Operation
    ...    description=restart tedge-agent
    ...    fragments={"c8y_Command":{"text":"sudo systemctl restart tedge-agent"}}
    Operation Should Be FAILED    ${operation}    failure_reason=.*interrupted before completion.*    timeout=120
    ${pid_after}=    Get Service PID    tedge-agent
    Should Not Be Equal    ${pid_before}    ${pid_after}    msg=tedge-agent should have been restarted

    # The command must not be run again once the agent has resumed
    Execute Command    sleep 15
    ${pid_final}=    Get Service PID    tedge-agent
    Should Be Equal    ${pid_after}    ${pid_final}    msg=tedge-agent should have been restarted only once
    [Teardown]    Run Keywords
    ...    Execute Command    rm -f /etc/sudoers.d/tedge-shell-execute
    ...    AND    Get Logs

Executes the command using the shell configured in tedge.toml
    Execute Command    cmd=printf '#!/bin/sh\\necho custom shell\\n' >/usr/bin/tedge-test-shell
    Execute Command    chmod a+x /usr/bin/tedge-test-shell
    Execute Command    tedge config set shell.path /usr/bin/tedge-test-shell

    ${operation}=    Cumulocity.Create Operation
    ...    description=echo helloworld
    ...    fragments={"c8y_Command":{"text":"echo helloworld"}}
    Operation Should Be SUCCESSFUL    ${operation}
    Should Be Equal    ${operation.to_json()["c8y_Command"]["result"]}    custom shell\n

Supports the shell_execute command without any cloud
    Execute Command
    ...    tedge mqtt pub --retain te/device/main///cmd/shell_execute/local-1234 '{"status":"init","command":"echo hello"}'
    ${messages}=    Should Have MQTT Messages
    ...    te/device/main///cmd/shell_execute/local-1234
    ...    message_contains="status":"successful"
    ...    minimum=1
    Should Contain    ${messages[0]}    hello
    [Teardown]    Execute Command    tedge mqtt pub --retain te/device/main///cmd/shell_execute/local-1234 ''

Supports disabling the Cumulocity c8y_Command operation
    Execute Command    tedge config set c8y.enable.shell_execute false
    Execute Command    rm -f /etc/tedge/operations/c8y/c8y_Command

    Restart Service    tedge-mapper-c8y
    Service Health Status Should Be Up    tedge-mapper-c8y
    Should Not Contain Supported Operations    c8y_Command

    ${operation}=    Cumulocity.Create Operation
    ...    description=echo helloworld
    ...    fragments={"c8y_Command":{"text":"echo helloworld"}}
    Operation Should Be PENDING    ${operation}    timeout=30

    # Cleanup the pending operation, as it would otherwise pollute the test report output
    Execute Command    tedge mqtt pub c8y/s/us '505,${operation.to_json()["id"]},Cancelled operation'
    Operation Should Be FAILED    ${operation}

Restores the workflow definition when it has been removed
    Execute Command    rm -f /etc/tedge/operations/shell_execute.toml
    Restart Service    tedge-agent
    Service Health Status Should Be Up    tedge-agent
    File Should Exist    /etc/tedge/operations/shell_execute.toml

Supports disabling the shell_execute command on the device
    Execute Command    touch /etc/tedge/operations/shell_execute.toml.disabled
    Execute Command    rm -f /etc/tedge/operations/shell_execute.toml
    Restart Service    tedge-agent
    Service Health Status Should Be Up    tedge-agent
    File Should Not Exist    /etc/tedge/operations/shell_execute.toml

Supports disabling the shell_execute command in the agent configuration
    Execute Command    tedge config set agent.enable.shell_execute false
    Execute Command    rm -f /etc/tedge/operations/shell_execute.toml
    Restart Service    tedge-agent
    Service Health Status Should Be Up    tedge-agent
    File Should Not Exist    /etc/tedge/operations/shell_execute.toml

    Execute Command    tedge config set agent.enable.shell_execute true
    Restart Service    tedge-agent
    Service Health Status Should Be Up    tedge-agent
    File Should Exist    /etc/tedge/operations/shell_execute.toml

Check Successful shell command with literal double quotes output
    ${operation}=    Cumulocity.Execute Shell Command    echo \\"helloworld\\"
    Operation Should Be SUCCESSFUL    ${operation}
    Should Be Equal    ${operation.to_json()["c8y_Command"]["result"]}    "helloworld"\n

Execute multiline shell command
    ${operation}=    Cumulocity.Execute Shell Command    echo "hello"${\n}echo "world"
    Operation Should Be SUCCESSFUL    ${operation}
    Should Be Equal    ${operation.to_json()["c8y_Command"]["result"]}    hello\nworld\n

Removes the terminal escape sequences from the output
    [Documentation]    Cumulocity rejects a status update containing control characters,
    ...    leaving the operation in the EXECUTING state
    ${operation}=    Cumulocity.Execute Shell Command    printf '\\033[31mhello\\033[0m\\n'
    Operation Should Be SUCCESSFUL    ${operation}
    Should Be Equal    ${operation.to_json()["c8y_Command"]["result"]}    hello\n

Removes a two-character escape sequence from the output
    ${operation}=    Cumulocity.Execute Shell Command    printf 'a\\033b'
    Operation Should Be SUCCESSFUL    ${operation}
    Should Be Equal    ${operation.to_json()["c8y_Command"]["result"]}    a

Removes the control characters from the output
    ${operation}=    Cumulocity.Execute Shell Command    printf 'a\\001b\\002c\\tend\\n'
    Operation Should Be SUCCESSFUL    ${operation}
    Should Be Equal    ${operation.to_json()["c8y_Command"]["result"]}    abc\tend\n

Removes the terminal escape sequences from the failure reason
    ${operation}=    Cumulocity.Execute Shell Command
    ...    printf '\\033[31merror\\033[0m\\n' >&2; exit 1
    Operation Should Be FAILED    ${operation}    failure_reason=.*Command returned exit code 1: error$

Uses the last line with visible text as the failure reason
    [Documentation]    A last line holding only escape sequences, e.g. resetting the colors,
    ...    has nothing to read once they are removed
    ${operation}=    Cumulocity.Execute Shell Command
    ...    printf '\\033[31merror\\n\\033[0m' >&2; exit 1
    Operation Should Be FAILED    ${operation}    failure_reason=.*Command returned exit code 1: error$

Uses the last line with visible text as the failure reason after a tput color reset
    [Documentation]    `tput sgr0` prints `ESC ( B ESC [ m`, which is not only a color escape sequence
    ${operation}=    Cumulocity.Execute Shell Command
    ...    printf 'error\\n\\033(B\\033[m' >&2; exit 1
    Operation Should Be FAILED    ${operation}    failure_reason=.*Command returned exit code 1: error$

Disables the colors of the commands following the NO_COLOR or CLICOLOR conventions
    ${operation}=    Cumulocity.Execute Shell Command    text=echo "NO_COLOR=$NO_COLOR CLICOLOR=$CLICOLOR"
    Operation Should Be SUCCESSFUL    ${operation}
    Should Be Equal    ${operation.to_json()["c8y_Command"]["result"]}    NO_COLOR=1 CLICOLOR=0\n

Commands fail if the data.path does not exist and include the path in the failure reason
    [Tags]    \#3796
    Execute Command    cmd=tedge config set data.path /dummy
    ${operation}=    Cumulocity.Execute Shell Command    echo helloworld
    Operation Should Be FAILED
    ...    ${operation}
    ...    failure_reason=.*the configured data.path '/dummy' does not exist.*

Commands fail if the data.path is not writable and include the write error in the failure reason
    # A data dir which cannot be written by the tedge user fails like a full disk would
    Execute Command    cmd=mkdir -p /var/readonly && chmod 555 /var/readonly
    Execute Command    cmd=tedge config set data.path /var/readonly
    ${operation}=    Cumulocity.Execute Shell Command    echo helloworld
    Operation Should Be FAILED
    ...    ${operation}
    ...    failure_reason=.*The command could not be started, as writing to '/var/readonly/tedge-shell-plugin/.+' failed: Permission denied.*

Restarting tedge-agent from a command is reported with the result set by the command
    ${pid_before}=    Get Service PID    tedge-agent
    ${operation}=    Cumulocity.Execute Shell Command
    ...    text=echo before the restart; tedge-shell-plugin set-result --outcome successful && sudo tedge service restart tedge-agent
    Operation Should Be SUCCESSFUL    ${operation}    timeout=120
    Should Be Equal
    ...    ${operation.to_json()["c8y_Command"]["result"]}
    ...    before the restart\n<the command has been interrupted, its output may be incomplete>\n
    ${pid_after}=    Get Service PID    tedge-agent
    Should Not Be Equal    ${pid_before}    ${pid_after}    msg=tedge-agent should have been restarted

Rebooting the device from a command is reported with the result set by the command
    Execute Command
    ...    cmd=echo 'tedge ALL = (ALL) NOPASSWD:SETENV: /usr/bin/tedge, /sbin/shutdown, /usr/sbin/reboot' > /etc/sudoers.d/tedge-shell-execute
    ${operation}=    Cumulocity.Execute Shell Command
    ...    text=echo before the reboot; tedge-shell-plugin set-result --outcome successful && sudo reboot
    Operation Should Be SUCCESSFUL    ${operation}    timeout=300
    Should Contain
    ...    ${operation.to_json()["c8y_Command"]["result"]}
    ...    before the reboot\n
    [Teardown]    Run Keywords
    ...    Execute Command    rm -f /etc/sudoers.d/tedge-shell-execute
    ...    AND    Get Logs

Stopping tedge-agent while collecting the outcome of a command reports that outcome
    [Documentation]    systemd also kills the collect script when the agent stops, e.g. on a reboot
    ...    started by the command, which must not fail the command.
    ...    See https://github.com/thin-edge/thin-edge.io/issues/4445
    ...    Whether the stopping agent handles the end of the killed script is a race,
    ...    hence the scenario is repeated.
    [Tags]    \#4445
    FOR    ${i}    IN RANGE    3
        Stop tedge-agent While Collecting A Command Outcome    local-4445-${i}
    END

Restarting tedge-agent from a command is reported with the failure set by the command
    ${operation}=    Cumulocity.Execute Shell Command
    ...    text=tedge-shell-plugin set-result --outcome failed --reason 'Failed to do something' && sudo tedge service restart tedge-agent
    Operation Should Be FAILED
    ...    ${operation}
    ...    failure_reason=Failed to do something
    ...    timeout=120

Setting a result does not hide the failure of a command which is not interrupted
    ${operation}=    Cumulocity.Execute Shell Command
    ...    text=tedge-shell-plugin set-result --outcome successful && echo restart failed >&2 && exit 1
    Operation Should Be FAILED    ${operation}    failure_reason=.*Command returned exit code 1: restart failed.*


*** Keywords ***
Custom Setup
    ${DEVICE_SN}=    Setup
    Set Test Variable    $DEVICE_SN
    Device Should Exist    ${DEVICE_SN}

Stop tedge-agent While Collecting A Command Outcome
    [Documentation]    The command leaves a process holding the lock of its job files,
    ...    to keep the collect script waiting until the agent is stopped.
    ...    The collect script is only started once the command has completed,
    ...    so the command gives this process time to wait for the lock before completing.
    [Arguments]    ${cmd_id}
    VAR    ${topic}=    te/device/main///cmd/shell_execute/${cmd_id}
    # Expanded on the device by the shell running the command, which is given its id by the plugin
    VAR    ${lock}=    $(tedge config get data.path)/tedge-shell-plugin/$SHELL_EXECUTE_CMD_ID/lock
    Execute Command
    ...    cmd=tedge mqtt pub --retain ${topic} '{"status":"init","command":"lock=${lock}; echo started; setsid flock $lock sleep 300 >/dev/null 2>&1 & sleep 1"}'
    Should Have MQTT Messages    ${topic}    message_contains="status":"collect"
    # The [t] keeps pgrep from matching the shell running this very command line
    Execute Command
    ...    timeout 30 sh -c 'until pgrep -f "[t]edge-shell-plugin collect --keep --cmd-id ${cmd_id}"; do sleep 0.5; done'
    Execute Command
    ...    flock -n "$(tedge config get data.path)/tedge-shell-plugin/${cmd_id}/lock" true
    ...    exp_exit_code=1
    Restart Service    tedge-agent
    ${messages}=    Should Have MQTT Messages
    ...    ${topic}
    ...    message_pattern=.*"status":"(successful|failed)".*
    ...    timeout=60
    Should Contain    ${messages[0]}    "status":"successful"
    Should Contain    ${messages[0]}    started
    # Kept by the collect step, then removed by the next step
    Execute Command    test ! -e "$(tedge config get data.path)/tedge-shell-plugin/${cmd_id}"
    Execute Command    tedge mqtt pub --retain ${topic} ''
