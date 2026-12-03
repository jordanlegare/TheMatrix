FROM alpine:3.22

RUN apk add --no-cache iptables iproute2
COPY entrypoint.sh /usr/local/bin/thematrix-nat-router
RUN chmod 0755 /usr/local/bin/thematrix-nat-router
ENTRYPOINT ["/usr/local/bin/thematrix-nat-router"]
