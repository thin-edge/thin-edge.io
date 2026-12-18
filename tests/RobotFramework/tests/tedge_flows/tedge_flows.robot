*** Settings ***
Library             JSONLibrary
Library             ThinEdgeIO
Resource            fs_dynamic_reload.resource

Suite Setup         Custom Setup
Suite Teardown      Get Logs

Test Tags           theme:flows


*** Test Cases ***
Normalizes flows-dir path
    [Documentation]    Checks flows are printed correctly when using relative paths, e.g. `.`, `../` or when using symlinks
    VAR    ${flows_dir}    /etc/tedge/mappers/local/flows
    VAR    ${child_dir}    ${flows_dir}/childdir
    VAR    ${symlink}    ${flows_dir}.link
    Execute Command    cmd=rm -rf ${child_dir} ${symlink}
    Execute Command    cmd=mkdir ${child_dir}
    Execute Command    cmd=ln -s ${flows_dir} ${symlink}

    ${out1}    Execute Command    cmd=cd ${flows_dir} && tedge flows test --flows-dir . "" "" 2>&1    exp_exit_code=0
    ${out2}    Execute Command    cmd=cd ${child_dir} && tedge flows test --flows-dir ../ "" "" 2>&1    exp_exit_code=0
    ${out3}    Execute Command    cmd=tedge flows test --flows-dir ${symlink} "" "" 2>&1    exp_exit_code=0
    ${out4}    Execute Command
    ...    cmd=tedge flows test --flows-dir ${symlink} "" "" --flow ${flows_dir}/events.js 2>&1
    ...    exp_exit_code=0

    # test shouldn't fail due to invalid path (path containing .)
    # TODO: should we return an error exit code if any flow in test failed to compile? Currently we return 0.
    VAR    ${fail_due_to_invalid_path}    The flow name cannot be derived
    Should Not Contain    ${out1}    ${fail_due_to_invalid_path}
    Should Not Contain    ${out2}    ${fail_due_to_invalid_path}
    Should Not Contain    ${out3}    ${fail_due_to_invalid_path}
    Should Not Contain    ${out4}    ${fail_due_to_invalid_path}

    [Teardown]    Execute Command    cmd=rm -rf ${child_dir} ${symlink}

Add missing timestamps
    ${transformed_msg}    Execute Command
    ...    tedge flows test --processing-time "2025-06-27 11:31:02" te/device/main///m/ '{}'
    Should Contain    ${transformed_msg}    item="time":"2025-06-27T11:31:02.000Z"

Convert timestamps to ISO
    ${transformed_msg}    Execute Command    tedge flows test te/device/main///m/ '{"time": 1751023862.000}'
    Should Contain    ${transformed_msg}    item="time":"2025-06-27T11:31:02.000Z"

Convert message timestamps to local time
    Execute Command    ln -sf /usr/share/zoneinfo/Australia/Brisbane /etc/localtime
    ${transformed_msg}    Execute Command
    ...    tedge flows test --flow get-localtime.js --processing-time "2025-11-19T11:31:02" t {}
    Should Contain    ${transformed_msg}    item="time":"Wed Nov 19 2025 21:31:02 GMT+1000"
    Should Contain    ${transformed_msg}    item="utc":"2025-11-19T11:31:02.000Z"
    Should Contain    ${transformed_msg}    item="local":"2025-11-19T21:31:02.000
    [Teardown]    Execute Command    ln -sf /usr/share/zoneinfo/Etc/UTC /etc/localtime

Extract measurement type from topic
    ${transformed_msg}    Execute Command
    ...    tedge flows test te/device/main///m/environment '{"temperature": 258}'
    Should Contain
    ...    ${transformed_msg}
    ...    item="type":"environment"

Use default measurement type
    ${transformed_msg}    Execute Command
    ...    tedge flows test te/device/main///m/ '{"temperature": 258}'
    Should Contain
    ...    ${transformed_msg}
    ...    item="type":"ThinEdgeMeasurement"

Translate complex tedge json to c8y json
    ${transformed_msg}    Execute Command
    ...    tedge flows test te/device/main///m/environment '{"time":"2025-06-27T08:11:05.301804125Z", "temperature": 258, "location": {"latitude": 32.54, "longitude": -117.67, "altitude": 98.6 }, "pressure": 98}'
    ...    strip=True
    Should Be Equal
    ...    ${transformed_msg}
    ...    [c8y/measurement/measurements/create] {"type":"environment","time":"2025-06-27T08:11:05.301804125Z","temperature":{"temperature":{"value":258}},"location":{"latitude":{"value":32.54},"longitude":{"value":-117.67},"altitude":{"value":98.6}},"pressure":{"pressure":{"value":98}}}

Using base64 to encode tedge flows input
    ${encoded_input}    Execute Command
    ...    echo -n '{"time":"2025-06-27T08:11:05.301804125Z", "temperature": 258}' | base64 --wrap\=0
    ${transformed_msg}    Execute Command
    ...    tedge flows test --base64-input te/device/main///m/env ${encoded_input}
    ...    strip=True
    Should Be Equal
    ...    ${transformed_msg}
    ...    [c8y/measurement/measurements/create] {"type":"env","time":"2025-06-27T08:11:05.301804125Z","temperature":{"temperature":{"value":258}}}

Using base64 to encode tedge flows output
    ${encoded_output}    Execute Command
    ...    echo -n '{"type":"env","time":"2025-06-27T08:11:05.301804125Z","temperature":{"temperature":{"value":258}}}' | base64 --wrap\=0
    ${transformed_msg}    Execute Command
    ...    tedge flows test --base64-output te/device/main///m/env '{"time":"2025-06-27T08:11:05.301804125Z", "temperature": 258}'
    ...    strip=True
    Should Be Equal
    ...    ${transformed_msg}
    ...    [c8y/measurement/measurements/create] ${encoded_output}

Units are configured using topic metadata
    ${transformed_msg}    Execute Command
    ...    cat /etc/tedge/data/measurements.samples | awk '{ print $2 }' FS\='INPUT:' | tedge flows test
    ...    strip=True
    ${expected_msg}    Execute Command
    ...    cat /etc/tedge/data/measurements.samples | awk '{ if ($2) print $2 }' FS\='OUTPUT: '
    ...    strip=True
    Should Be Equal
    ...    ${transformed_msg}
    ...    ${expected_msg}

Entity registration data are passed around using the context
    Install Flow    context-flows    device_registration.toml
    Install Flow    context-flows    device_events.toml
    ${transformed_msg}    Execute Command
    ...    cat /etc/tedge/data/registrations.samples | awk '{ print $2 }' FS\='INPUT:' | tedge flows test --final-on-interval
    ...    strip=True
    ${expected_msg}    Execute Command
    ...    cat /etc/tedge/data/registrations.samples | awk '{ if ($2) print $2 }' FS\='OUTPUT: '
    ...    strip=True
    Should Be Equal
    ...    ${transformed_msg}
    ...    ${expected_msg}
    [Teardown]    Uninstall Flow    device_*.toml

Computing average over a time window
    ${transformed_msg}    Execute Command
    ...    cat /etc/tedge/data/average.samples | awk '{ print $2 }' FS\='INPUT:' | tedge flows test --final-on-interval --flow /etc/tedge/mappers/local/flows/average.js
    ...    strip=True
    ${expected_msg}    Execute Command
    ...    cat /etc/tedge/data/average.samples | awk '{ if ($2) print $2 }' FS\='OUTPUT: '
    ...    strip=True
    Should Be Equal
    ...    ${transformed_msg}
    ...    ${expected_msg}

Each instance of a script must have its own static state
    Install Flow    counting-flows    count-measurements.toml
    Install Flow    counting-flows    count-events.toml
    ${transformed_msg}    Execute Command
    ...    cat /etc/tedge/data/count-messages.samples | awk '{ print $2 }' FS\='INPUT:' | tedge flows test --final-on-interval | sort
    ...    strip=True
    ${expected_msg}    Execute Command
    ...    cat /etc/tedge/data/count-messages.samples | awk '{ if ($2) print $2 }' FS\='OUTPUT: ' | sort
    ...    strip=True
    Should Be Equal
    ...    ${transformed_msg}
    ...    ${expected_msg}
    [Teardown]    Uninstall Flow    count-*.toml

Running tedge-mapper-local
    Install Flow    counting-flows    count-events.toml
    Execute Command    tedge mqtt sub test/count/e --duration 2s | grep '{}'
    [Teardown]    Uninstall Flow    count-events.toml

Consuming messages from a process stdout
    Install Flow    journalctl-flows    journalctl-follow.toml
    ${test_start}    Get Unix Timestamp
    Restart Service    tedge-agent
    ${messages}    Should Have MQTT Messages    topic=log/journalctl-follow    minimum=10    date_from=${test_start}
    Should Not Be Empty    ${messages[0]}    msg=Output should not be empty lines
    [Teardown]    Uninstall Flow    journalctl-follow.toml

Consuming messages from a process stdout, periodically
    Install Flow    journalctl-flows    journalctl-cursor.toml
    ${test_start}    Get Unix Timestamp
    Restart Service    tedge-agent
    ${messages}    Should Have MQTT Messages    topic=log/journalctl-cursor    minimum=1    date_from=${test_start}
    Should Not Be Empty    ${messages[0]}    msg=Output should not be empty lines
    [Teardown]    Uninstall Flow    journalctl-cursor.toml

Consuming messages from a process using a relative path command
    [Documentation]    Relative paths in [input.process] command are resolved against the flows directory
    ThinEdgeIO.Transfer To Device
    ...    ${CURDIR}/relative-process-flows/relative-script.sh
    ...    /etc/tedge/mappers/local/flows/relative-script.sh
    Install Flow    relative-process-flows    relative-process.toml
    ${start}    Get Unix Timestamp
    ${messages}    Should Have MQTT Messages
    ...    topic=test/relative-process
    ...    minimum=1
    ...    date_from=${start}
    ...    message_contains=hello-from-relative-path
    [Teardown]    Run Keywords
    ...    Uninstall Flow    relative-process.toml
    ...    AND    Execute Command    cmd=rm -f /etc/tedge/mappers/local/flows/relative-script.sh

Consuming messages from a process command with a relative path argument
    [Documentation]    When [input.process] uses a relative path as a command argument, the cwd is
    ...    set to the flows directory so the path resolves correctly
    ThinEdgeIO.Transfer To Device
    ...    ${CURDIR}/relative-process-flows/relative-cwd-data.json
    ...    /etc/tedge/mappers/local/flows/relative-cwd-data.json
    Install Flow    relative-process-flows    relative-cwd.toml
    ${start}    Get Unix Timestamp
    ${messages}    Should Have MQTT Messages
    ...    topic=test/relative-cwd
    ...    minimum=1
    ...    date_from=${start}
    ...    message_contains=hello-from-relative-cwd
    [Teardown]    Run Keywords
    ...    Uninstall Flow    relative-cwd.toml
    ...    AND    Execute Command    cmd=rm -f /etc/tedge/mappers/local/flows/relative-cwd-data.json

Consuming messages from the tail of file
    Install Flow    input-flows    tail-named-pipe.toml
    ${start}    Get Unix Timestamp
    Execute Command    echo hello>/tmp/events
    Should Have MQTT Messages    topic=log/events    message_contains=hello    minimum=1    date_from=${start}
    [Teardown]    Uninstall Flow    tail-named-pipe.toml

Consuming messages from multiple MQTT inputs
    Install Nested Flow    multiple-mqtt-inputs
    MQTT Input Should Be Routed    test/multiple-mqtt-inputs/a    from-mqtt-a    test/multiple-mqtt-inputs/out
    MQTT Input Should Be Routed    test/multiple-mqtt-inputs/b    from-mqtt-b    test/multiple-mqtt-inputs/out
    [Teardown]    Uninstall Nested Flow    multiple-mqtt-inputs

Consuming messages from multiple file inputs
    Create Test Pipes    /tmp/multiple-file-inputs-a /tmp/multiple-file-inputs-b
    Install Nested Flow    multiple-file-inputs
    Write To Pipe And Assert MQTT Output
    ...    path=/tmp/multiple-file-inputs-a
    ...    input_topic=test/multiple-file-inputs/a
    ...    payload=from-file-a
    ...    output_topic=test/multiple-file-inputs/out
    Write To Pipe And Assert MQTT Output
    ...    path=/tmp/multiple-file-inputs-b
    ...    input_topic=test/multiple-file-inputs/b
    ...    payload=from-file-b
    ...    output_topic=test/multiple-file-inputs/out
    [Teardown]    Run Keywords
    ...    Uninstall Nested Flow    multiple-file-inputs
    ...    AND    Remove Test Pipes    /tmp/multiple-file-inputs-a /tmp/multiple-file-inputs-b

Consuming messages from multiple process inputs
    Create Test Pipes    /tmp/multiple-process-inputs-a /tmp/multiple-process-inputs-b
    Install Nested Flow    multiple-process-inputs
    Write To Pipe And Assert MQTT Output
    ...    path=/tmp/multiple-process-inputs-a
    ...    input_topic=test/multiple-process-inputs/a
    ...    payload=from-process-a
    ...    output_topic=test/multiple-process-inputs/out
    Write To Pipe And Assert MQTT Output
    ...    path=/tmp/multiple-process-inputs-b
    ...    input_topic=test/multiple-process-inputs/b
    ...    payload=from-process-b
    ...    output_topic=test/multiple-process-inputs/out
    [Teardown]    Run Keywords
    ...    Uninstall Nested Flow    multiple-process-inputs
    ...    AND    Remove Test Pipes    /tmp/multiple-process-inputs-a /tmp/multiple-process-inputs-b

Consuming messages from mixed input types
    Create Test Pipes    /tmp/mixed-inputs-file /tmp/mixed-inputs-process
    Install Nested Flow    mixed-inputs
    MQTT Input Should Be Routed    test/mixed-inputs/mqtt    from-mqtt    test/mixed-inputs/out
    Write To Pipe And Assert MQTT Output
    ...    path=/tmp/mixed-inputs-file
    ...    input_topic=test/mixed-inputs/file
    ...    payload=from-file
    ...    output_topic=test/mixed-inputs/out
    Write To Pipe And Assert MQTT Output
    ...    path=/tmp/mixed-inputs-process
    ...    input_topic=test/mixed-inputs/process
    ...    payload=from-process
    ...    output_topic=test/mixed-inputs/out
    [Teardown]    Run Keywords
    ...    Uninstall Nested Flow    mixed-inputs
    ...    AND    Remove Test Pipes    /tmp/mixed-inputs-file /tmp/mixed-inputs-process

Consuming messages from a file, periodically
    Install Flow    input-flows    read-file-periodically.toml
    Execute Command    echo hello >/tmp/file.input
    Execute Command    tedge mqtt sub test/file/input --duration 1s | grep hello
    Execute Command    echo world >/tmp/file.input
    Execute Command    tedge mqtt sub test/file/input --duration 1s | grep world
    Execute Command    rm /tmp/file.input
    Execute Command
    ...    tedge mqtt sub test/file/input --duration 1s | grep 'Fail to poll /tmp/file.input'
    Execute Command    echo 'hello world' >/tmp/file.input
    Execute Command    tedge mqtt sub test/file/input --duration 1s | grep 'hello world'
    [Teardown]    Uninstall Flow    read-file-periodically.toml

Appending messages to a file
    Execute Command    cmd=rm -f /tmp/events.log
    Install Flow    input-flows    append-to-file.toml
    Execute Command    for i in $(seq 3); do tedge mqtt pub seq/events "$i"; done
    Execute Command    grep '\\[seq/events\\] 1' /tmp/events.log
    Execute Command    grep '\\[seq/events\\] 2' /tmp/events.log
    Execute Command    grep '\\[seq/events\\] 3' /tmp/events.log
    [Teardown]    Run Keywords    Uninstall Flow    append-to-file.toml    AND    Execute Command    cmd=rm -f /tmp/events.log

Writing message payload bytes to a file
    Execute Command    cmd=rm -f /tmp/bytes.out
    Install Flow    input-flows    write-bytes-file.toml
    Execute Command    tedge mqtt pub seq/bytes first
    # Binary payload which isn't valid UTF-8: 0x00 0xff 0x0a 0xc3
    Execute Command    cmd=tedge mqtt pub --base64 seq/bytes AP8Kww==
    # The file only contains the payload bytes of the last message, without the topic or a trailing newline
    Execute Command
    ...    cmd=for i in $(seq 10); do printf '\\000\\377\\n\\303' | cmp -s - /tmp/bytes.out && exit 0; sleep 1; done; exit 1
    [Teardown]    Run Keywords    Uninstall Flow    write-bytes-file.toml    AND    Execute Command    cmd=rm -f /tmp/bytes.out

Reloading a broken script when its permission is fixed
    # Break the script and make sure tedge-mapper-local can no more handle measurements
    Execute Command    chmod a-r /etc/tedge/mappers/local/flows/te_to_c8y.js
    Restart Service    tedge-mapper-local
    ${transformed_msg}    Execute Command
    ...    sudo -u tedge tedge flows test te/device/main///m/ '{"temperature": 258}'
    ...    stdout=${False}
    ...    stderr=${True}
    Should Contain
    ...    ${transformed_msg}
    ...    item=Failed to compile flow /etc/tedge/mappers/local/flows/measurements.toml
    Should Contain
    ...    ${transformed_msg}
    ...    item=Cannot read file /etc/tedge/mappers/local/flows/te_to_c8y.js
    # Then fix the script
    Execute Command    chmod a+r /etc/tedge/mappers/local/flows/te_to_c8y.js
    ${start}    Get Unix Timestamp
    Execute Command    tedge mqtt pub te/device/main///m/ '{"temperature": 259.12}'
    Should Have MQTT Messages
    ...    topic=c8y/#
    ...    minimum=1
    ...    message_contains="temperature":{"temperature":{"value":259.12}}
    ...    date_from=${start}
    [Teardown]    Execute Command    cmd=chmod a+r /etc/tedge/mappers/local/flows/te_to_c8y.js

Publishing transformation errors
    Install Flow    input-flows    publish-js-errors.toml
    ${start}    Get Unix Timestamp
    Execute Command    tedge mqtt pub collectd/foo 12345:6789
    Should Have MQTT Messages
    ...    topic=test/errors
    ...    minimum=1
    ...    message_contains=JS Exception: Not a collectd topic
    ...    date_from=${start}

    ${start}    Get Unix Timestamp
    Execute Command    tedge mqtt pub collectd/a/b/c foo,bar
    Should Have MQTT Messages
    ...    topic=test/errors
    ...    minimum=1
    ...    message_contains=JS Exception: Not a collectd payload
    ...    date_from=${start}

    ${start}    Get Unix Timestamp
    Execute Command    tedge mqtt pub collectd/a/b/c 12345:6789
    ${messages}    Should Have MQTT Messages
    ...    topic=test/output
    ...    minimum=1
    ...    message_contains=time
    ...    date_from=${start}
    ${message}    JSONLibrary.Convert String To Json    ${messages[0]}
    Should Be Equal As Integers    ${message["time"]}    12345
    Should Be Equal As Integers    ${message["b"]["c"]}    6789
    [Teardown]    Uninstall Flow    publish-js-errors.toml

Nested flow directory
    Install Nested Flow    sensor-flows
    ${start}    Get Unix Timestamp
    Execute Command    tedge mqtt pub sensor/temperature 42
    ${messages}    Should Have MQTT Messages
    ...    topic=te/sensor
    ...    minimum=1
    ...    date_from=${start}
    ${message}    JSONLibrary.Convert String To Json    ${messages[0]}
    Should Be Equal As Integers    ${message["temperature"]}    42
    [Teardown]    Uninstall Nested Flow    sensor-flows

Monitor flow definition updates
    ${start}    Get Unix Timestamp
    Execute Command    touch /etc/tedge/mappers/local/flows/collectd.toml
    Should Have MQTT Messages
    ...    topic=te/device/main/service/tedge-mapper-local/status/flows
    ...    date_from=${start}
    ...    message_contains=collectd.toml

Display flows definitions directory
    ${directory}    Execute Command    tedge flows config-dir    strip=${True}
    Should Be Equal    ${directory}    /etc/tedge/mappers/local/flows

Flow is added/removed when a directory is moved in/out
    Execute Command
    ...    cmd=rm -rf /myflow /tmp/myflow /etc/tedge/mappers/local/myflow /etc/tedge/mappers/local/flows/myflow
    # note: in the test image /tmp is on different filesystem, so moving between there and flows dir creates and deletes files in flows dir fs
    # moving between flows dir and its parent dir is in the same filesystem, so creates Modified events (it's technically only a rename)

    # docker prevents us from copying to /tmp directly if /tmp if tmpfs
    ThinEdgeIO.Transfer To Device    ${CURDIR}/nested-flows/myflow    /myflow
    Execute Command    mv /myflow /tmp/myflow

    # first test with a different filesystem
    Move Directory And Assert it's added and removed    /tmp/myflow    after moving directory into flows dir

    # now test on the same filesystem
    Execute Command    mv /tmp/myflow /etc/tedge/mappers/local/myflow
    Move Directory And Assert it's added and removed
    ...    /etc/tedge/mappers/local/myflow
    ...    after moving directory into flows dir

    # flow should be reloaded also when it was loaded at startup, not only when it was added via autoreload
    Stop Service    tedge-mapper-local
    Execute Command    mv /etc/tedge/mappers/local/myflow /etc/tedge/mappers/local/flows/myflow
    Assert flow is not running
    Start Service    tedge-mapper-local
    Assert flow is running    after starting service with flow present

    Execute Command    mv /etc/tedge/mappers/local/flows/myflow /etc/tedge/mappers/local/myflow
    Assert flow is not running    after removing flow running from startup

    # check that flow is disabled if we move the directory that contain scripts the flow uses
    Stop Service    tedge-mapper-local
    Execute Command    mv /etc/tedge/mappers/local/myflow /etc/tedge/mappers/local/flows/myflow
    Assert flow is not running
    Start Service    tedge-mapper-local
    Assert flow is running    after starting service with flow with scripts dir present

    Execute Command    mv /etc/tedge/mappers/local/flows/myflow /etc/tedge/mappers/local/myflow
    Assert flow is not running    after moving scripts dir inside the flow
    [Teardown]    Run Keywords
    ...    Execute Command    cmd=rm -rf /myflow /tmp/myflow /etc/tedge/mappers/local/myflow /etc/tedge/mappers/local/flows/myflow
    ...    AND
    ...    Start Service    tedge-mapper-local

Setting MQTT attributes
    Install Nested Flow    mqtt-flows
    Execute Command    tedge mqtt pub alarms/temperature "The temperature is high"
    Execute Command    sleep 0.1
    ${message}    Execute Command    tedge mqtt sub te/alarms -C 1 -W 1
    Should Contain    ${message}    The temperature is high
    [Teardown]    Uninstall Nested Flow    mqtt-flows

Order of flow definition updates does not matter
    # Start with a working flow
    ${start}    Get Unix Timestamp
    Execute Command    sleep 0.1
    ThinEdgeIO.Transfer To Device
    ...    ${CURDIR}/issue-3978/test-old.js
    ...    /etc/tedge/mappers/local/flows/issue-3978/test-old.js
    ThinEdgeIO.Transfer To Device
    ...    ${CURDIR}/issue-3978/test-v1.toml
    ...    /etc/tedge/mappers/local/flows/issue-3978/test.toml
    Should Have MQTT Messages
    ...    topic=te/device/main/service/tedge-mapper-local/status/flows
    ...    date_from=${start}
    ...    message_pattern=.*issue-3978/test.toml.*"status":"updated".*

    # Check the flow is actually working
    ${start}    Get Unix Timestamp
    Execute Command    sleep 0.1
    Execute Command    tedge mqtt pub test/in '' --qos 1
    ${messages}    Should Have MQTT Messages
    ...    topic=test/out
    ...    minimum=1
    ...    date_from=${start}
    Should Be Equal    ${messages[0]}    {"old":"I am from test-old.js"}

    # Update the flow definition, forgetting to provide the new script
    ${start}    Get Unix Timestamp
    Execute Command    sleep 0.1
    ThinEdgeIO.Transfer To Device    ${CURDIR}/issue-3978/test-v2.toml    /etc/tedge/data/
    Execute Command    mv /etc/tedge/data/test-v2.toml /etc/tedge/mappers/local/flows/issue-3978/test.toml
    Should Have MQTT Messages
    ...    topic=te/device/main/service/tedge-mapper-local/status/flows
    ...    date_from=${start}
    ...    message_pattern=.*issue-3978/test.toml.*"status":"broken".*

    # The new version of the flow has not been loaded because broken
    # and is no more running
    ${start}    Get Unix Timestamp
    Execute Command    sleep 0.1
    Execute Command    tedge mqtt pub test/in '' --qos 1
    Should Not Have MQTT Messages
    ...    topic=test/out
    ...    date_from=${start}
    ...    message_contains={"old":"I am from test-old.js"}

    # Push the new script
    ${start}    Get Unix Timestamp
    Execute Command    sleep 0.1
    ThinEdgeIO.Transfer To Device
    ...    ${CURDIR}/issue-3978/test-new.js
    ...    /etc/tedge/mappers/local/flows/issue-3978/test-new.js

    # The new version of flow must be reloaded
    Should Have MQTT Messages
    ...    topic=te/device/main/service/tedge-mapper-local/status/flows
    ...    date_from=${start}
    ...    message_pattern=.*issue-3978/test.toml.*"status":"updated".*

    # And effective
    ${start}    Get Unix Timestamp
    Execute Command    sleep 0.1
    Execute Command    tedge mqtt pub test/in '' --qos 1
    ${messages}    Should Have MQTT Messages
    ...    topic=test/out
    ...    minimum=1
    ...    date_from=${start}
    Should Be Equal    ${messages[0]}    {"new":"I am from test-new.js"}

    [Teardown]    Uninstall Nested Flow    issue-3978

Params are dynamically reloaded
    Execute Command    cmd=rm -fr /etc/tedge/mappers/local/flows/greeting-flows
    ${start}    Get Unix Timestamp
    ThinEdgeIO.Transfer To Device
    ...    ${CURDIR}/greeting-flows/hello.js
    ...    /etc/tedge/mappers/local/flows/greeting-flows/hello.js
    ThinEdgeIO.Transfer To Device
    ...    ${CURDIR}/greeting-flows/hello.toml
    ...    /etc/tedge/mappers/local/flows/greeting-flows/hello.toml
    Should Have MQTT Messages
    ...    topic=te/device/main/service/tedge-mapper-local/status/flows
    ...    date_from=${start}
    ...    message_contains=greeting-flows/hello.toml

    # Since there is no params.toml file, the default greeting message is used
    ${start}    Get Unix Timestamp
    Execute Command    tedge mqtt pub hello/in hi
    Should Have MQTT Messages
    ...    topic=hello/out
    ...    minimum=1
    ...    date_from=${start}
    ...    message_contains=Hello World!

    # When params are added the flow is reloaded
    ${start}    Get Unix Timestamp
    ThinEdgeIO.Transfer To Device
    ...    ${CURDIR}/greeting-flows/params.toml
    ...    /etc/tedge/mappers/local/flows/greeting-flows/params.toml
    Should Have MQTT Messages
    ...    topic=te/device/main/service/tedge-mapper-local/status/flows
    ...    date_from=${start}
    ...    message_contains=greeting-flows/hello.toml

    # The greeting message from params is used
    ${start}    Get Unix Timestamp
    Execute Command    tedge mqtt pub hello/in hi
    Should Have MQTT Messages
    ...    topic=hello/out
    ...    minimum=1
    ...    date_from=${start}
    ...    message_contains=Have a nice day!

    # When params are updated the flow is reloaded
    ${start}    Get Unix Timestamp
    ThinEdgeIO.Transfer To Device
    ...    ${CURDIR}/greeting-flows/updated-params.toml
    ...    /etc/tedge/mappers/local/flows/greeting-flows/params.toml
    Should Have MQTT Messages
    ...    topic=te/device/main/service/tedge-mapper-local/status/flows
    ...    date_from=${start}
    ...    message_contains=greeting-flows/hello.toml

    # The greeting message from params is used
    ${start}    Get Unix Timestamp
    Execute Command    tedge mqtt pub hello/in hi
    Should Have MQTT Messages
    ...    topic=hello/out
    ...    minimum=1
    ...    date_from=${start}
    ...    message_contains=Enjoy your day!

    # When params are broken the flow is successfully reloaded anyway
    ${start}    Get Unix Timestamp
    ThinEdgeIO.Transfer To Device
    ...    ${CURDIR}/greeting-flows/broken-params.toml
    ...    /etc/tedge/mappers/local/flows/greeting-flows/params.toml
    Should Have MQTT Messages
    ...    topic=te/device/main/service/tedge-mapper-local/status/flows
    ...    date_from=${start}
    ...    message_contains=greeting-flows/hello.toml

    # But the default params are then used
    ${start}    Get Unix Timestamp
    Execute Command    tedge mqtt pub hello/in hi
    Should Have MQTT Messages
    ...    topic=hello/out
    ...    minimum=1
    ...    date_from=${start}
    ...    message_contains=Hello World!

    # `params.toml.template` provides default values when `params.toml` is broken or incomplete
    ${start}    Get Unix Timestamp
    Execute Command    rm /etc/tedge/mappers/local/flows/greeting-flows/params.toml
    ThinEdgeIO.Transfer To Device
    ...    ${CURDIR}/greeting-flows/updated-params.toml
    ...    /etc/tedge/mappers/local/flows/greeting-flows/params.toml.template
    Should Have MQTT Messages
    ...    topic=te/device/main/service/tedge-mapper-local/status/flows
    ...    date_from=${start}
    ...    message_contains=greeting-flows/hello.toml

    # The greeting message from params.toml.template is used
    ${start}    Get Unix Timestamp
    Execute Command    tedge mqtt pub hello/in hi
    Should Have MQTT Messages
    ...    topic=hello/out
    ...    minimum=1
    ...    date_from=${start}
    ...    message_contains=Enjoy your day!
    [Teardown]    Uninstall Nested Flow    greeting-flows

Flow with static mqtt topic loop is rejected at load time
    Install Flow    infinite-loop-flows    mqtt-static-loop.toml
    Service Logs Should Contain    tedge-mapper-local    Flow 'mqtt-static-loop' defines an infinite loop

    ${errors}    Execute Command
    ...    tedge flows test te/loop/test '{}'
    ...    stdout=${False}
    ...    stderr=${True}
    Should Contain    ${errors}    Flow 'mqtt-static-loop' defines an infinite loop
    [Teardown]    Uninstall Flow    mqtt-static-loop.toml

Flow with mqtt runtime loop drops messages
    Install Flow    infinite-loop-flows    mqtt-runtime-loop.toml
    Execute Command    tedge mqtt pub te/loop/test '{}'
    Service Logs Should Contain
    ...    tedge-mapper-local
    ...    Flow 'mqtt-runtime-loop' is dropping output message to 'te/loop/test' to prevent an infinite loop

    ${errors}    Execute Command
    ...    tedge flows test te/loop/test '{}'
    ...    stdout=${False}
    ...    stderr=${True}
    Should Contain
    ...    ${errors}
    ...    Flow 'mqtt-runtime-loop' is dropping output message to 'te/loop/test' to prevent an infinite loop
    [Teardown]    Uninstall Flow    mqtt-runtime-loop.toml

Flow with static file path loop is rejected at load time
    Install Flow    infinite-loop-flows    file-loop.toml
    Service Logs Should Contain    tedge-mapper-local    Flow 'file-loop' defines an infinite loop

    ${errors}    Execute Command
    ...    tedge flows test te/anything '{}'
    ...    stdout=${False}
    ...    stderr=${True}
    Should Contain    ${errors}    Flow 'file-loop' defines an infinite loop
    [Teardown]    Uninstall Flow    file-loop.toml

Loop detection skipped for single script test
    ${output}    Execute Command    tedge flows test --flow circuit-breaker.js loopback/test '{}'
    Should Contain    ${output}    [loopback/test] {}

Flow with loop detection disabled
    [Documentation]    Testing the loop.toml flow with controlled loop that eventually breaks, using expect_loop=true in the flow definition
    Install Flow    finite-loop-flows    loop.toml
    Execute Command    tedge mqtt pub loopback '{}'
    Should Have MQTT Messages
    ...    topic=te/device/main///a/too-many-messages
    ...    message_contains=too many messages
    [Teardown]    Uninstall Flow    loop.toml

Script runs onStartup function
    # Pause briefly to ensure we are after the last test/retry and any previous logs
    Execute Command    sleep 1
    ${start}    Get Unix Timestamp

    Install Nested Flow    onstartup

    # assert on_startups are run in order
    ${messages}    Logs Should Contain
    ...    JavaScript.Console: "onstartup
    ...    min_matches=3
    ...    max_matches=3
    ...    date_from=${start}
    Should Contain    ${messages}[0]    JavaScript.Console: "onstartup on_startup 1"
    Should Contain    ${messages}[1]    JavaScript.Console: "onstartup on_startup 2"
    Should Contain    ${messages}[2]    JavaScript.Console: "onstartup on_message 2"

    ${messages}    Should Have MQTT Messages
    ...    topic=test/onstartup
    ...    message_contains=onstartup
    ...    maximum=2
    ...    date_from=${start}
    Should Be Equal    ${messages}[0]    onstartup on_startup 2
    Should Be Equal    ${messages}[1]    onstartup on_message 2

    Execute Command    sleep 1
    ${start}    Get Unix Timestamp

    # emit Modified event to trigger reload of 1st step, 2nd step should reload as well
    Execute Command    echo "// script modifications..." >> /etc/tedge/mappers/local/flows/onstartup/on-startup1.js

    ${messages}    Logs Should Contain
    ...    JavaScript.Console: "onstartup
    ...    min_matches=2
    ...    max_matches=2
    ...    date_from=${start}
    Should Contain    ${messages}[0]    JavaScript.Console: "onstartup on_startup 1"
    Should Contain    ${messages}[1]    JavaScript.Console: "onstartup on_message 2"

    ${messages}    Should Have MQTT Messages
    ...    topic=test/onstartup
    ...    message_contains=onstartup
    ...    minimum=1
    ...    maximum=1
    ...    date_from=${start}
    Should Be Equal    ${messages}[0]    onstartup on_message 2

    Execute Command    sleep 1
    ${start}    Get Unix Timestamp

    # emit Modified event to trigger reload of 2nd step, 1st step should not rerun onstartup
    Execute Command    echo "// script modifications..." >> /etc/tedge/mappers/local/flows/onstartup/on-startup2.js

    ${messages}    Logs Should Contain
    ...    JavaScript.Console: "onstartup
    ...    min_matches=1
    ...    max_matches=1
    ...    date_from=${start}
    Should Contain    ${messages}[0]    JavaScript.Console: "onstartup on_startup 2"
    ${messages}    Should Have MQTT Messages
    ...    topic=test/onstartup
    ...    message_contains=on_startup
    ...    minimum=1
    ...    maximum=1
    ...    date_from=${start}
    Should Be Equal    ${messages}[0]    onstartup on_startup 2
    [Teardown]    Uninstall Nested Flow    onstartup


*** Keywords ***
Custom Setup
    ${DEVICE_SN}    Setup
    Set Suite Variable    $DEVICE_SN
    Copy Configuration Files
    Configure flows
    Start Service    tedge-mapper-local

Copy Configuration Files
    ThinEdgeIO.Transfer To Device    ${CURDIR}/flows/*.js    /etc/tedge/mappers/local/flows/
    ThinEdgeIO.Transfer To Device    ${CURDIR}/flows/*.toml    /etc/tedge/mappers/local/flows/
    ThinEdgeIO.Transfer To Device    ${CURDIR}/flows/*.samples    /etc/tedge/data/

Install Flow
    [Arguments]    ${directory}    ${definition_file}
    ${start}    Get Unix Timestamp
    ThinEdgeIO.Transfer To Device    ${CURDIR}/${directory}/${definition_file}    /etc/tedge/mappers/local/flows/
    Should Have MQTT Messages
    ...    topic=te/device/main/service/tedge-mapper-local/status/flows
    ...    date_from=${start}
    ...    message_contains=${definition_file}

Uninstall Flow
    [Arguments]    ${definition_file}
    Execute Command    cmd=rm -f /etc/tedge/mappers/local/flows/${definition_file}

Install Nested Flow
    [Arguments]    ${directory}
    Remove Nested Flow Directories    ${directory}
    ${start}    Get Unix Timestamp
    # Transfer to parent dir + move to minimize reloads of flows and scripts.
    ThinEdgeIO.Transfer To Device    ${CURDIR}/${directory}/*    /etc/tedge/mappers/local/${directory}/
    Execute Command    mv /etc/tedge/mappers/local/${directory} /etc/tedge/mappers/local/flows/${directory}
    Should Have MQTT Messages
    ...    topic=te/device/main/service/tedge-mapper-local/status/flows
    ...    date_from=${start}
    ...    message_contains=${directory}

Uninstall Nested Flow
    [Arguments]    ${directory}
    Remove Nested Flow Directories    ${directory}

Remove Nested Flow Directories
    [Arguments]    ${directory}
    Execute Command
    ...    cmd=rm -fr /etc/tedge/mappers/local/${directory} /etc/tedge/mappers/local/flows/${directory}

Create Test Pipes
    [Arguments]    ${paths}
    Remove Test Pipes    ${paths}
    Execute Command    cmd=mkfifo ${paths}
    Execute Command    cmd=chmod a+rw ${paths}

Remove Test Pipes
    [Arguments]    ${paths}
    Execute Command    cmd=rm -f ${paths}

MQTT Input Should Be Routed
    [Arguments]    ${input_topic}    ${payload}    ${output_topic}
    ${start}    Get Unix Timestamp
    Execute Command    tedge mqtt pub ${input_topic} ${payload}
    Should Have MQTT Messages
    ...    topic=${output_topic}
    ...    minimum=1
    ...    message_contains=${input_topic}:${payload}
    ...    date_from=${start}

Write To Pipe And Assert MQTT Output
    [Arguments]    ${path}    ${input_topic}    ${payload}    ${output_topic}
    ${start}    Get Unix Timestamp
    Execute Command    cmd=timeout 5 sh -c 'printf "%s\n" "${payload}" > ${path}'
    Should Have MQTT Messages
    ...    topic=${output_topic}
    ...    minimum=1
    ...    message_contains=${input_topic}:${payload}
    ...    date_from=${start}

Configure flows
    # Required by tail-named-pipe.toml
    Execute Command    mkfifo /tmp/events
    Execute Command    chmod a+r /tmp/events
    # Required by journalctl.toml
    Execute Command
    ...    cmd=echo 'tedge ALL = (ALL) NOPASSWD:SETENV: /usr/bin/journalctl' | sudo tee -a /etc/sudoers.d/tedge
