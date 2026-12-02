#include "../wirehub_driver.h"

#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct counter_state {
    int32_t value;
    int connected;
} counter_state;

static void *WIREHUB_CALL create_counter(void)
{
    counter_state *counter = calloc(1, sizeof(counter_state));
    if (counter != NULL) {
        counter->value = 41;
    }
    return counter;
}

static void WIREHUB_CALL destroy_counter(void *session)
{
    free(session);
}

static int32_t reply(const char *text, uint8_t *out, size_t capacity, size_t *size, int32_t status)
{
    const size_t length = strlen(text);
    if (length > capacity) {
        return WIREHUB_INVALID;
    }
    memcpy(out, text, length);
    *size = length;
    return status;
}

/* The sample uses the host's compact JSON for a single fixed-address DINT. */
static int32_t read_counter(counter_state *counter, const char *json, uint8_t *out, size_t capacity, size_t *size)
{
    size_t count = 0;
    for (const char *item = json; (item = strstr(item, "\"id\":")) != NULL; item += 5) {
        ++count;
    }

    if (capacity < 2) {
        return WIREHUB_INVALID;
    }
    out[(*size)++] = '[';
    for (size_t index = 0; index < count; ++index) {
        char reading[120];
        const int length = snprintf(
            reading, sizeof(reading),
            "%s{\"Ok\":{\"value\":{\"Int32\":%d},\"quality\":\"Good\",\"source_timestamp\":null}}",
            index == 0 ? "" : ",", counter->value);
        if (length < 0 || (size_t)length >= sizeof(reading) || (size_t)length >= capacity - *size) {
            *size = 0;
            return WIREHUB_INVALID;
        }
        memcpy(out + *size, reading, (size_t)length);
        *size += (size_t)length;
    }
    out[(*size)++] = ']';
    return WIREHUB_OK;
}

static int32_t WIREHUB_CALL invoke_counter(
    void *session, uint32_t operation,
    const uint8_t *input, size_t input_size,
    uint8_t *output, size_t capacity, size_t *size)
{
    counter_state *counter = session;
    *size = 0;
    switch (operation) {
    case WIREHUB_VALIDATE:
        return reply("null", output, capacity, size, WIREHUB_OK);
    case WIREHUB_CONNECT:
        counter->connected = 1;
        return reply("null", output, capacity, size, WIREHUB_OK);
    case WIREHUB_DISCONNECT:
        counter->connected = 0;
        return reply("null", output, capacity, size, WIREHUB_OK);
    default:
        break;
    }

    if (!counter->connected) {
        return reply("session disconnected", output, capacity, size, WIREHUB_IO_FAILURE);
    }
    if (operation == WIREHUB_BROWSE) {
        return reply("[\"counter\"]", output, capacity, size, WIREHUB_OK);
    }
    char *json = malloc(input_size + 1);
    if (json == NULL) {
        return WIREHUB_IO_FAILURE;
    }
    memcpy(json, input, input_size);
    json[input_size] = '\0';

    int32_t status = WIREHUB_INVALID;
    if (operation == WIREHUB_READ_BATCH) {
        status = read_counter(counter, json, output, capacity, size);
    } else if (operation == WIREHUB_WRITE) {
        const char *prefix = "\"Int32\":";
        const char *value = strstr(json, prefix);
        if (value == NULL) {
            status = reply("counter requires an Int32", output, capacity, size, WIREHUB_WRITE_REJECTED);
        } else {
            value += strlen(prefix);
            char *end = NULL;
            const long parsed = strtol(value, &end, 10);
            if (end == value || *end != '}' || parsed < INT32_MIN || parsed > INT32_MAX) {
                status = reply("invalid Int32", output, capacity, size, WIREHUB_WRITE_REJECTED);
            } else {
                counter->value = (int32_t)parsed;
                status = reply("null", output, capacity, size, WIREHUB_OK);
            }
        }
    }
    free(json);
    return status;
}

const wirehub_driver_api_v1 *WIREHUB_CALL wirehub_driver_v1(void)
{
    static const wirehub_driver_api_v1 api = {
        sizeof(wirehub_driver_api_v1), 1, 0, create_counter, destroy_counter, invoke_counter
    };
    return &api;
}
