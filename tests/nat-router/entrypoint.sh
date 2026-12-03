#!/bin/sh
set -eu

# The container is first attached to the WAN bridge (eth0), then its private
# LAN bridge (eth1). Wait until both interfaces exist before enabling forwarding.
while [ ! -d /sys/class/net/eth0 ] || [ ! -d /sys/class/net/eth1 ]; do
    sleep 0.1
done

iptables -P FORWARD DROP
iptables -A FORWARD -i eth1 -o eth0 -m conntrack --ctstate NEW,ESTABLISHED,RELATED -j ACCEPT
iptables -A FORWARD -i eth0 -o eth1 -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
# Reject unsolicited WAN-to-LAN connections explicitly so tests receive a
# prompt connection error instead of waiting for a TCP retransmission timeout.
iptables -A FORWARD -i eth0 -o eth1 -m conntrack --ctstate NEW -j REJECT --reject-with icmp-admin-prohibited
iptables -t nat -A POSTROUTING -o eth0 -j MASQUERADE

touch /tmp/thematrix-nat-ready
while :; do sleep 3600; done
