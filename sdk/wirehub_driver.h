#ifndef WIREHUB_DRIVER_H
#define WIREHUB_DRIVER_H

#include <stddef.h>
#include <stdint.h>

#if defined(_WIN32)
  #define WIREHUB_EXPORT __declspec(dllexport)
  #define WIREHUB_CALL __cdecl
#else
  #define WIREHUB_EXPORT __attribute__((visibility("default")))
  #define WIREHUB_CALL
#endif

#ifdef __cplusplus
extern "C" {
#endif

enum wirehub_operation {
    WIREHUB_VALIDATE = 1,
    WIREHUB_CONNECT = 2,
    WIREHUB_BROWSE = 3,
    WIREHUB_READ_BATCH = 4,
    WIREHUB_WRITE = 5,
    WIREHUB_DISCONNECT = 6
};

enum wirehub_result {
    WIREHUB_OK = 0,
    WIREHUB_INVALID = 1,
    WIREHUB_WRITE_REJECTED = 2,
    WIREHUB_IO_FAILURE = 3
};

typedef struct wirehub_driver_api_v1 {
    uint32_t size;
    uint32_t abi_major;
    uint32_t abi_minor;
    void *(WIREHUB_CALL *create)(void);
    void (WIREHUB_CALL *destroy)(void *session);
    int32_t (WIREHUB_CALL *invoke)(
        void *session, uint32_t operation,
        const uint8_t *input, size_t input_size,
        uint8_t *output, size_t output_capacity, size_t *output_size);
} wirehub_driver_api_v1;

WIREHUB_EXPORT const wirehub_driver_api_v1 *WIREHUB_CALL wirehub_driver_v1(void);

#ifdef __cplusplus
}
#endif

#endif
