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
