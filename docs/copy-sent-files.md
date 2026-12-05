# Copying a file an agent sends

Files shown with the send_file tool get a Copy button next to Save on the desktop and Android apps.

- Text, markdown and code files copy their text. Pictures copy as an image. Other files have no Copy button.
- The decision is `agent_ui::transcript::copy_plan`, a pure function over name, mime and size.
- Text limit: Android hands the clip to the clipboard service in one Binder transaction. The Binder buffer is `BINDER_VM_SIZE`, 1 MiB minus two pages (`libs/binder/ProcessState.cpp` in AOSP, and "currently 1MB" in the TransactionTooLargeException reference). A Java string crosses in a Parcel as UTF-16, two bytes per character, so the text limit is half of that minus one page: `CLIPBOARD_TEXT_MAX`, 516096 bytes. UTF-8 bytes are never fewer than characters, so the file size is a safe stand-in for the character count. Above it the card says "Too large to copy, use Download".
- Picture limit: 20 MB, the attachment limit. Pictures reach the Android clipboard as a content address served by the `ClipFiles` provider, not through the Binder buffer.
- Desktop uses the system clipboard through arboard, text and image.
