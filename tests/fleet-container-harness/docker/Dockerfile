FROM debian:stable-slim

RUN apt-get update && \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      openssh-server socat iproute2 iptables ca-certificates curl && \
    rm -rf /var/lib/apt/lists/* && \
    useradd -ms /bin/bash agent && \
    mkdir -p /var/run/sshd /home/agent/.ssh && \
    chown -R agent:agent /home/agent/.ssh

# Minimal SSH config for harness use
RUN echo "PermitRootLogin no" >> /etc/ssh/sshd_config && \
    echo "PasswordAuthentication no" >> /etc/ssh/sshd_config && \
    echo "PubkeyAuthentication yes" >> /etc/ssh/sshd_config && \
    echo "AuthorizedKeysFile /home/agent/.ssh/authorized_keys" >> /etc/ssh/sshd_config && \
    echo "GatewayPorts yes" >> /etc/ssh/sshd_config

EXPOSE 22
CMD ["/usr/sbin/sshd","-D","-e"]
