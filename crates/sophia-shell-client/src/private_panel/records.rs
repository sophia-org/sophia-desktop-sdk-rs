//! Fixed full-frame records. Only local, already admitted dimensions and
//! identities enter these encoders. Validate the entire expected record,
//! including length, generation, sequence, rectangle and reserved fields.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Binding {
    pub profile: Profile,
    pub grant: ContentGrant,
    pub channel: u64,
    pub allocation: ContentAllocationId,
    pub output: ContentOutputId,
    pub width: u32,
    pub height: u32,
}

impl Binding {
    pub fn panel(profile: Profile, grant: ContentGrant) -> Self {
        Self {
            profile,
            grant,
            channel: grant.connection_epoch,
            allocation: ALLOCATION,
            output: OUTPUT,
            width: WIDTH,
            height: HEIGHT,
        }
    }

    fn packet(self, kind: u8, words: &[u64], ints: &[u32]) -> Vec<u8> {
        let len = 32 + 8 * words.len() + 4 * ints.len();
        let mut out = Vec::with_capacity(len);
        out.extend(self.profile.prefix);
        out.push(kind);
        out.extend((len as u32).to_le_bytes());
        out.extend(self.grant.connection_epoch.to_le_bytes());
        out.extend(self.grant.content_grant_epoch.to_le_bytes());
        out.extend(self.channel.to_le_bytes());
        for w in words {
            out.extend(w.to_le_bytes());
        }
        for i in ints {
            out.extend(i.to_le_bytes());
        }
        out
    }

    pub fn discovery(self, topology: u64) -> Vec<u8> {
        let a = self.allocation;
        let o = self.output;
        self.packet(
            b'D',
            &[
                topology,
                a.id,
                a.generation,
                o.id,
                o.generation,
                self.width.into(),
                self.height.into(),
            ],
            &[],
        )
    }

    pub fn frame(self, number: u64, resource: ContentResourceId) -> Frame {
        Frame {
            binding: self,
            number,
            resource,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Frame {
    binding: Binding,
    number: u64,
    resource: ContentResourceId,
}

impl Frame {
    pub fn offer(self, topology: u64) -> Vec<u8> {
        let b = self.binding;
        let (a, o) = (b.allocation, b.output);
        let (w, h) = (b.width, b.height);
        b.packet(
            b'O',
            &[
                self.number,
                self.resource.id,
                self.resource.generation,
                a.id,
                a.generation,
                o.id,
                o.generation,
                topology,
            ],
            &[w, h, w * 4, 1, 0, 0, w, h],
        )
    }

    fn extent(self) -> u64 {
        u64::from(self.binding.width) * u64::from(self.binding.height) * 4
    }

    pub fn request(self, sequence: u64) -> Vec<u8> {
        let b = self.binding;
        b.packet(
            b'Q',
            &[
                sequence,
                self.number,
                self.resource.id,
                self.resource.generation,
            ],
            &[0, 0, b.width, b.height, self.extent() as u32, 0, 0, 0],
        )
    }

    pub fn accepted(self, sequence: u64, bytes: &[u8]) -> Result<bool> {
        let grant = self.binding.grant;
        let event = decode_shell_file_record(bytes, ShellFileClass::Event).map_err(codec)?;
        let expected = ShellFileTransactionRecord {
            transaction: TransactionId::from_raw(self.number),
            record: ShellContentRecord::ResourceStatus(ContentResourceStatus {
                grant,
                resource: self.resource,
                status: 2,
                reason: 0,
                next_ordinal: 0,
                admitted_bytes: self.extent(),
            }),
        };
        Ok(event.header.connection_epoch == grant.connection_epoch
            && event.header.sequence == sequence
            && decode_shell_file_resource_status(bytes).map_err(codec)? == expected)
    }

    pub fn release(self, sequence: u64) -> Vec<u8> {
        self.binding.packet(
            b'R',
            &[
                sequence,
                self.number,
                self.resource.id,
                self.resource.generation,
                0,
                0,
                0,
                0,
            ],
            &[],
        )
    }
}
