const utf8 = new TextDecoder();

export function onMessage(message, context) {
    const { topic = "te/device/main///m/collectd" } = context.config;
    let groups = message.topic.split('/')
    // Collectd ends each payload with a null char, following the C convention
    let text = utf8.decode(message.payload).replace(/\0$/, '')
    let data = text.split(':')

    if (groups.length < 4) {
        throw new Error("Not a collectd topic");
    }

    if (data.length < 2) {
        throw new Error("Not a collectd payload");
    }

    let group = groups[2]
    let measurement = groups[3]
    let time = data[0]
    let value = data[1]

    return [{
        topic: topic,
        payload: `{"time": ${time}, "${group}": {"${measurement}": ${value}}}`
    }]
}
