/* SPDX-License-Identifier: GPL-2.0 */
/*
 * wlinject - minimal radiotap frame injector for 802.11 monitor interfaces.
 *
 * Phase 0 spike tool for the fake-Wi-Fi/AWDL plan. Also the seed of the
 * reims-wifi-radio helper's TX path: radiotap header + raw 802.11 frame +
 * AF_PACKET on a monitor interface. No external dependencies.
 *
 * Usage:
 *   wlinject <iface> probe --src AA:BB:CC:DD:EE:FF [--chan N] [--ssid S]
 *                          [--count N] [--interval-us U]
 *   wlinject <iface> raw <hex-frame-bytes> [--chan N] [--count N]
 *                        [--interval-us U]
 *
 * Needs root (or CAP_NET_RAW) and <iface> in monitor mode on --chan.
 */
#include <arpa/inet.h>
#include <errno.h>
#include <endian.h>
#include <net/if.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/types.h>
#include <unistd.h>
#include <linux/if_ether.h>
#include <linux/if_packet.h>

#ifndef ETH_P_802_11
#define ETH_P_802_11 0x0019 /* 802.11 frames (glibc if_ether.h lacks it) */
#endif

/* Minimal radiotap: it_present = RATES (bit 2) | CHANNEL (bit 3).
 * Offsets follow the radiotap alignment rules:
 *   0..7   header (version, pad, len=14, present)
 *   8      rate (u8, IEEE 500 kbit/s units, MSB set = OFDM)
 *   9      padding
 *   10     channel frequency in MHz (u16)
 *   12     channel flags (u16, 0: Linux drivers key off the frequency)
 */
#define RTAP_LEN 14

struct rtap {
	uint8_t version;
	uint8_t pad;
	uint16_t len;
	uint32_t present;
	uint8_t rate;
	uint8_t pad2;
	uint16_t freq;
	uint16_t chanflags;
} __attribute__((packed));

_Static_assert(sizeof(struct rtap) == RTAP_LEN, "radiotap header size");

static void usage(void)
{
	fprintf(stderr,
		"usage: wlinject <iface> probe --src AA:BB:CC:DD:EE:FF [--chan N] [--ssid S]\n"
		"                              [--count N] [--interval-us U] [--print]\n"
		"       wlinject <iface> raw <hexbytes> [--chan N] [--count N]\n"
		"                              [--interval-us U] [--print]\n"
		"defaults: --chan 149 --count 1 --interval-us 100000\n"
		"--print: hexdump the frame instead of sending (no root needed)\n");
	exit(2);
}

static int parse_mac(const char *s, unsigned char out[6])
{
	unsigned v[6];

	if (sscanf(s, "%2x:%2x:%2x:%2x:%2x:%2x",
		   &v[0], &v[1], &v[2], &v[3], &v[4], &v[5]) != 6)
		return -1;
	for (int i = 0; i < 6; i++) {
		if (v[i] > 0xff)
			return -1;
		out[i] = (unsigned char)v[i];
	}
	return 0;
}

static int chan_to_freq(int ch)
{
	if (ch >= 1 && ch <= 13)
		return 2407 + 5 * ch;
	if (ch == 14)
		return 2484;
	if (ch >= 36 && ch <= 177)
		return 5000 + 5 * ch;
	return -1;
}

static int hexframe(const char *s, unsigned char *out, size_t cap, size_t *len)
{
	size_t n = 0;
	int hi = -1;

	for (; *s; s++) {
		int c = (unsigned char)*s, d;

		if (c == ':' || c == ' ' || c == '-')
			continue;
		if (c >= '0' && c <= '9')
			d = c - '0';
		else if (c >= 'a' && c <= 'f')
			d = c - 'a' + 10;
		else if (c >= 'A' && c <= 'F')
			d = c - 'A' + 10;
		else
			return -1;
		if (hi < 0) {
			hi = d;
		} else {
			if (n >= cap)
				return -1;
			out[n++] = (unsigned char)((hi << 4) | d);
			hi = -1;
		}
	}
	if (hi >= 0)
		return -1; /* odd number of digits */
	*len = n;
	return n > 0 ? 0 : -1;
}

int main(int argc, char **argv)
{
	const char *iface, *sub, *src_s = NULL, *ssid = NULL, *hex = NULL;
	int chan = 149, freq, fd, ifindex;
	unsigned long count = 1, interval_us = 100000, n;
	int print_frame = 0;
	unsigned char src[6] = { 0x02, 0x00, 0x00, 0x00, 0x00, 0x01 };
	unsigned char frame[512];
	size_t blen = 0;
	struct rtap *rt;
	struct ifreq ifr;
	struct sockaddr_ll sll;
	struct timeval t0, t1;

	if (argc < 3)
		usage();
	iface = argv[1];
	sub = argv[2];
	if (strcmp(sub, "probe") && strcmp(sub, "raw"))
		usage();
	if (!strcmp(sub, "raw")) {
		if (argc < 4)
			usage();
		hex = argv[3];
		argv += 3;
		argc -= 3;
	} else {
		argv += 2;
		argc -= 2;
	}
	while (argc > 1) {
		argc--;
		argv++;
		if (!strcmp(*argv, "--src") && argc > 1) {
			argc--;
			argv++;
			src_s = *argv;
		} else if (!strcmp(*argv, "--ssid") && argc > 1) {
			argc--;
			argv++;
			ssid = *argv;
		} else if (!strcmp(*argv, "--chan") && argc > 1) {
			argc--;
			argv++;
			chan = atoi(*argv);
		} else if (!strcmp(*argv, "--count") && argc > 1) {
			argc--;
			argv++;
			count = strtoul(*argv, NULL, 0);
		} else if (!strcmp(*argv, "--interval-us") && argc > 1) {
			argc--;
			argv++;
			interval_us = strtoul(*argv, NULL, 0);
		} else if (!strcmp(*argv, "--print")) {
			print_frame = 1;
		} else {
			usage();
		}
	}
	if (src_s && parse_mac(src_s, src) < 0) {
		fprintf(stderr, "bad --src mac: %s\n", src_s);
		return 1;
	}
	freq = chan_to_freq(chan);
	if (freq < 0) {
		fprintf(stderr, "bad channel: %d\n", chan);
		return 1;
	}

	/* Build the raw 802.11 body at frame + RTAP_LEN. */
	if (!strcmp(sub, "raw")) {
		if (hexframe(hex, frame + RTAP_LEN,
			     sizeof(frame) - RTAP_LEN, &blen) < 0) {
			fprintf(stderr, "bad hex frame\n");
			return 1;
		}
	} else {
		static const unsigned char bcast[6] = { 0xff, 0xff, 0xff,
			0xff, 0xff, 0xff };
		/* Supported Rates: hostapd-based APs (and possibly the iPhone
		 * hotspot) drop probe requests without one. Mandatory rates
		 * for the band, matching the injected rt->rate. */
		static const unsigned char rates_5g[10] = { 0x01, 0x08,
			0x8c, 0x12, 0x98, 0x24, 0xb0, 0x48, 0x60, 0x6c };
		static const unsigned char rates_2g[6] = { 0x01, 0x04,
			0x02, 0x04, 0x0b, 0x16 };
		const unsigned char *rates = chan <= 14 ? rates_2g : rates_5g;
		size_t rateslen = chan <= 14 ? sizeof(rates_2g) : sizeof(rates_5g);
		size_t ssidlen = ssid ? strlen(ssid) : 0;
		unsigned char *b = frame + RTAP_LEN;

		if (ssidlen > 32) {
			fprintf(stderr, "ssid too long\n");
			return 1;
		}
		blen = 24 + 2 + ssidlen + rateslen;
		memset(frame, 0, RTAP_LEN + blen);
		b[0] = 0x40; /* management, probe request */
		/* duration 0, driver fills */
		memcpy(b + 4, bcast, 6);	/* dst */
		memcpy(b + 10, src, 6);		/* src (the MAC under test) */
		memcpy(b + 16, bcast, 6);	/* bssid */
		b[24] = 0x00;			/* SSID element, wildcard */
		b[25] = (unsigned char)ssidlen;
		if (ssidlen)
			memcpy(b + 26, ssid, ssidlen);
		memcpy(b + 26 + ssidlen, rates, rateslen);
	}

	rt = (struct rtap *)frame;
	rt->version = 0;
	rt->pad = 0;
	rt->len = htole16(RTAP_LEN);
	rt->present = htole32((1u << 2) | (1u << 3));
	rt->rate = chan <= 14 ? 0x02 : 0x8c; /* 1M DSSS / 6M OFDM, mandatory */
	rt->freq = htole16((uint16_t)freq);
	rt->chanflags = 0;

	if (print_frame) {
		for (size_t i = 0; i < RTAP_LEN + blen; i++)
			printf("%02x%s", frame[i], (i + 1) % 16 == 0 ? "\n" : " ");
		printf("\n");
		return 0;
	}

	fd = socket(AF_PACKET, SOCK_RAW, htons(ETH_P_802_11));
	if (fd < 0) {
		fprintf(stderr, "socket: %s (need root/CAP_NET_RAW)\n",
			strerror(errno));
		return 1;
	}
	memset(&ifr, 0, sizeof(ifr));
	snprintf(ifr.ifr_name, IFNAMSIZ, "%s", iface);
	if (ioctl(fd, SIOCGIFINDEX, &ifr) < 0) {
		fprintf(stderr, "SIOCGIFINDEX %s: %s\n", iface,
			strerror(errno));
		return 1;
	}
	ifindex = ifr.ifr_ifindex;
	memset(&sll, 0, sizeof(sll));
	sll.sll_family = AF_PACKET;
	sll.sll_protocol = htons(ETH_P_802_11);
	sll.sll_ifindex = ifindex;
	sll.sll_halen = 0;

	gettimeofday(&t0, NULL);
	for (n = 0; n < count; n++) {
		if (!strcmp(sub, "probe")) {
			/* distinct seq per injected frame, so the capture
			 * can count our own frames (response frames carry
			 * the AP's own sequence, not ours); sequence
			 * control: frag = low 4 bits, seq spans both octets */
			unsigned char *b = frame + RTAP_LEN;

			b[22] = (unsigned char)(n & 0x0f);
			b[23] = (unsigned char)(n >> 4);
		}
		if (sendto(fd, frame, RTAP_LEN + blen, 0,
			   (struct sockaddr *)&sll, sizeof(sll)) < 0) {
			fprintf(stderr, "sendto: %s\n", strerror(errno));
			return 1;
		}
		if (interval_us)
			usleep(interval_us);
	}
	gettimeofday(&t1, NULL);
	{
		double secs = (t1.tv_sec - t0.tv_sec) +
			      (t1.tv_usec - t0.tv_usec) / 1e6;

		printf("sent %lu frames (%zu B body) over %s ch%d (%d MHz): "
		       "%.3f s, %.1f f/s\n",
		       count, blen, iface, chan, freq, secs,
		       secs > 0 ? count / secs : 0.0);
	}
	return 0;
}
