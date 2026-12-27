# What the emulators are compared with

The values are made up; the names, the nesting, and the types are the
provider's. Compared with these pages on 2026-12-24:

- `api-gateway-v2-event.json`: payload format 2.0 in
  <https://docs.aws.amazon.com/apigateway/latest/developerguide/http-api-develop-integrations-lambda.html>.
  The 6 MB limit on an event and on a reply is in
  <https://docs.aws.amazon.com/lambda/latest/dg/gettingstarted-limits.html>.
- `wagi-environment.txt`: the variables listed in
  <https://github.com/deislabs/wagi/blob/main/docs/environment_variables.md>.
  `PATH_INFO` is decoded there, and `X_RAW_PATH_INFO` is not.

## What a function may answer

Read on 2026-12-27. The tests take these texts as they are.

**API Gateway**, "Lambda function response for format 2.0" in
<https://docs.aws.amazon.com/apigateway/latest/developerguide/http-api-develop-integrations-lambda.html>:

- "if your Lambda function returns valid JSON and doesn't return a
  statusCode: isBase64Encoded is false. statusCode is 200. content-type is
  application/json. body is the function's response."
  `api-gateway-v2-inferred.json` has the page's two examples: the output, and
  API Gateway's interpretation of it.
- A customized response has `cookies` (a list of texts), `isBase64Encoded`,
  `statusCode`, `headers` (a text each) and `body`.

The page says nothing about a `statusCode` that is no number or out of range, a
body that is no text or not the base64 it says it is, or an answer that is not
JSON. The emulator refuses those with a message by its own choice: the
mistake is in the function, and an empty `200` would hide it. That it takes a
status written as text, and a number or a truth value as a header's value,
is its choice too.

**Wagi**, <https://github.com/deislabs/wagi/blob/main/docs/writing_modules.md>:

- "At minimum, a WAGI module needs to output a content type header and an
  empty line."
- "One of the following headers MUST be set": `content-type: MEDIA_TYPE`, or
  `location: FULL_URL`, "a complete URL like `http://example.com/foo`".
- "Capitalization of the header name is unimportant."
- An error has two headers; the page's example is `Content-Type: text/plain`
  and `Status: 404`, with no reason phrase.

**CGI**, RFC 3875, <https://www.rfc-editor.org/rfc/rfc3875.txt>:

- 6.2.1: "status 200 'OK' is assumed if it is omitted".
- 6.2.3: for a `Location` alone, "the server MUST generate a 302 'Found' HTTP
  response message". (Of a path, 6.2.2 has the server answer the request for
  it itself. Wagi's page knows only a complete URL, and the emulator sends
  either on.)
- 6.3.3: a status is three digits and then a reason phrase. The phrase is this
  source's, and its absence is Wagi's; the emulator takes both.

Neither says what a host makes of a `Status` that is no status, or of output
without an empty line: the emulator answers `502` with a message. A module
that sets neither `content-type` nor `location` breaks the rule above, and the
emulator lets it pass.
