# Development only: the client of run.py behind a long, narrow line.
FROM python:3.12-alpine
RUN apk add -q --no-cache iproute2 iproute2-tc ethtool
COPY client.py line.sh /
ENTRYPOINT ["/line.sh"]
