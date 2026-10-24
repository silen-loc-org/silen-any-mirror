#include "bearssl_x509.h"
#include "bearssl_ssl.h"

int any_br_x509_decoder_last_error(br_x509_decoder_context *ctx) {
    return br_x509_decoder_last_error(ctx);
}

br_x509_pkey *any_br_x509_decoder_get_pkey(br_x509_decoder_context *ctx) {
    return br_x509_decoder_get_pkey(ctx);
}

int any_br_ssl_engine_last_error(const br_ssl_engine_context *cc) {
    return br_ssl_engine_last_error(cc);
}
