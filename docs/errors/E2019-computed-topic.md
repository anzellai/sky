# [E2019] COMPUTED TOPIC

The string pub/sub API (`Cmd.publish`, `Cmd.publishNoEcho`, `PubSub.publish`,
`PubSub.publishNoEcho`, `Sub.subscribeTopic`) is given a topic that is
computed at run time.

```text
-- COMPUTED TOPIC ------------------------------ src/Main.sky:29:17 [E2019]

27 | send : String -> Cmd Msg
28 | send id =
29 |     Cmd.publish (roomTopic id) 42
   |                 ^^^^^^^^^^^^^^

[send] `Cmd.publish` is given a topic computed at run time. The checker links
a publisher to its subscribers only through a topic it can read, so a computed
topic could carry a payload its subscriber cannot decode. Declare the topics
once with their payload codec, `rooms = PubSub.topicFamily "room" valueCodec`,
and write `Cmd.publishTo (PubSub.topicOf key rooms) value`. A string literal or
a top-level `String` constant is still accepted. See
docs/errors/E2019-computed-topic.md
```

Added in v0.32.6.

## What it covers

The string API carries the payload as `any`. For a topic the checker can read
(a string literal, or a top-level `String` constant whose body is a literal),
`[E2011]` requires every publisher and every subscriber of the topic to agree
on the payload type. A topic built at run time (`"room:" ++ id`, a parameter, a
`let` name) cannot be read, so an `Int` published where a subscriber decodes a
`String` built clean and failed on every delivery. The string API now refuses
such a topic.

## How to fix it

Use a typed topic. A `Topic a` holds the topic's name and the codec of its
payload, so the payload type is part of the topic's type:

```elm
-- doc-example: skip
import Std.PubSub as PubSub exposing (TopicFamily)

rooms : TopicFamily ChatLine
rooms =
    PubSub.topicFamily "room" chatLineCodec

-- publish (update)
Cmd.publishTo (PubSub.topicOf roomId rooms) line

-- publish (a Task, outside update)
PubSub.publishTo (PubSub.topicOf roomId rooms) line

-- subscribe
Sub.subscribeTo (PubSub.topicOf roomId rooms) GotLine

-- GotLine : Result Error ChatLine -> Msg
```

`PubSub.topicOf key family` is the topic `prefix:key`. For one fixed topic,
`PubSub.topic "chat" chatLineCodec`. The codec writes the payload on publish
and reads it on delivery; a payload it cannot read arrives as an `Err`.

If the topic is in fact fixed, make it a top-level constant:

```elm
-- doc-example: skip
chat : String
chat =
    "chat"
```
